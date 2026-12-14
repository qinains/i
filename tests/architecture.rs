//! Runtime composition contracts, workspace edges and source boundaries.
use i::kernel::{Component, Context, EffectScope, Fiber, ServiceKey};
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};

#[test]
fn obsolete_native_composition_entrypoints_are_not_shipped() {
    for path in [
        "src",
        "web",
        "crates/context-budget",
        "plugins/runtime/src/console",
        "plugins/runtime/src/share",
    ] {
        assert!(
            !Path::new(path).exists(),
            "obsolete composition entrypoint: {path}"
        );
    }
}

#[test]
fn native_kernel_handles_are_send_and_sync() {
    fn check<T: Send + Sync>() {}
    check::<Context>();
    check::<Fiber>();
    check::<EffectScope>();
}

#[tokio::test]
async fn one_definition_owns_independent_instances_and_typed_services() {
    let root = Context::new();
    let key = ServiceKey::<u32>::new("architecture.counter");
    root.provide(key.clone(), 7).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let values = seen.clone();
    let component = Arc::new(
        Component::new(move |ctx, config| {
            let values = values.clone();
            let key = key.clone();
            async move {
                let value = ctx.service(key)?.call(|value, _| *value)?;
                values.lock().unwrap().push((config, value));
                Ok(())
            }
        })
        .requires(ServiceKey::<u32>::new("architecture.counter")),
    );
    let first = root.mount(component.clone(), json!(1)).unwrap();
    let second = root.mount(component.clone(), json!(2)).unwrap();
    first.settled().await.unwrap();
    second.settled().await.unwrap();
    assert_ne!(first.id(), second.id());
    assert_eq!(root.instances(component.id()).len(), 2);
    let mut values = seen.lock().unwrap().clone();
    values.sort_by_key(|(config, _)| config.as_u64());
    assert_eq!(values, [(json!(1), 7), (json!(2), 7)]);
    assert!(root.shutdown().await.closed);
    assert!(root.mount(component, json!(3)).is_err());
}

#[test]
fn structured_errors_round_trip_without_losing_context() {
    use i::error::{AppError, ErrorCode};
    for code in [
        ErrorCode::InvalidPath,
        ErrorCode::PluginLoadFailed,
        ErrorCode::ConfigInvalid,
    ] {
        let error = AppError::with_context(code, "operation failed", "architecture contract");
        let encoded = serde_json::to_value(&error).unwrap();
        assert_eq!(encoded["code"], code.as_u32());
        let restored: AppError = serde_json::from_value(encoded).unwrap();
        assert_eq!(restored.code(), code);
        assert_eq!(restored.message(), "operation failed");
        assert_eq!(restored.context(), Some("architecture contract"));
    }
}

#[test]
fn core_dependency_direction_is_enforced() {
    let output = std::process::Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--locked",
            "--offline",
            "--no-deps",
            "--format-version",
            "1",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let graph: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let packages = graph["packages"].as_array().unwrap();
    let package = |name: &str| packages.iter().find(|p| p["name"] == name).unwrap();
    for dep in package("i-context-budget")["dependencies"]
        .as_array()
        .unwrap()
    {
        assert!(
            matches!(dep["name"].as_str(), Some("serde" | "serde_json")),
            "unexpected core dependency: {dep}"
        );
    }
    let edges: &[(&str, &[&str])] = &[
        (
            "i",
            &[
                "i-agent",
                "i-context-budget",
                "i-protocol",
                "i-tools",
                "i-wasm-protocol",
                "i-web",
                "i-kernel",
                "i-plugins",
                "i-services",
                "i-session",
            ],
        ),
        ("i-context-budget", &[]),
        ("i-wasm-protocol", &[]),
        ("i-wasm-package", &["i-wasm-protocol"]),
        ("i-wasm-sdk", &["i-wasm-protocol"]),
        ("i-relay", &[]),
        ("i-agent", &["i-context-budget", "i-policy", "i-protocol"]),
        ("i-kernel", &[]),
        ("i-policy", &[]),
        ("i-protocol", &[]),
        ("i-tools", &["i-protocol"]),
        ("i-session", &["i-protocol", "i-context-budget"]),
        (
            "i-services",
            &["i-session", "i-context-budget", "i-protocol"],
        ),
        ("i-terminal", &["i-session", "i-services", "i-protocol"]),
        ("i-plugins", &["i-services", "i-session", "i-terminal"]),
        (
            "i-web",
            &[
                "i-tools",
                "i-agent",
                "i-context-budget",
                "i-protocol",
                "i-wasm-protocol",
            ],
        ),
        ("i-chatgpt", &["i-context-budget"]),
    ];
    for member in packages {
        assert!(
            edges.iter().any(|(name, _)| member["name"] == *name),
            "declare the workspace dependency boundary for {}",
            member["name"]
        );
    }
    for &(name, allowed) in edges {
        for dep in package(name)["dependencies"].as_array().unwrap() {
            if dep["path"].is_string() {
                let target = dep["name"].as_str().unwrap();
                assert!(
                    allowed.contains(&target),
                    "unexpected edge: {name} -> {target}"
                );
                assert_eq!(
                    Path::new(dep["path"].as_str().unwrap()).join("Cargo.toml"),
                    Path::new(package(target)["manifest_path"].as_str().unwrap())
                );
            }
        }
    }
    let root = package("i");
    assert!(
        root["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["name"] == "i-plugins" && d["optional"] == true)
    );
}

#[test]
fn rust_modules_do_not_reach_into_other_packages() {
    fn check(dir: &Path) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                if !matches!(
                    entry.file_name().to_str(),
                    Some("target" | "node_modules" | "pkg" | "dist" | ".git")
                ) {
                    check(&path);
                }
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
                let source = std::fs::read_to_string(&path).unwrap();
                for line in source.lines() {
                    let line = line.trim_start();
                    if line.starts_with("#[path") || line.contains(concat!("include", "!(")) {
                        assert!(
                            !line.contains(['/', '\\']),
                            "cross-package Rust source import: {}: {line}",
                            path.display()
                        );
                    }
                }
            }
        }
    }
    for dir in ["apps", "clients", "crates", "plugins", "tests"] {
        check(Path::new(dir));
    }
}
