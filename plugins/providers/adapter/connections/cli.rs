use super::*;

pub fn run_cli(command: &str, args: &[String]) -> Result<i32> {
    use std::io::BufRead;
    let paths = AppPaths::desktop()?;
    if command == "plugins" && args.first().map(String::as_str) == Some("serve") {
        let id = args
            .get(1)
            .context("Usage: i plugins serve chatgpt|claude [--origin URL] [--port PORT]")?;
        let rest = &args[2..];
        let mut index = 0;
        while index < rest.len() {
            ensure!(
                matches!(rest[index].as_str(), "--origin" | "--port") && index + 1 < rest.len(),
                "Usage: i plugins serve NAME [--origin URL] [--port PORT]"
            );
            index += 2;
        }
        let exe = checked_exe(&paths, id, true)?;
        let data = credential_directory(&paths, &[], id)?;
        let mut command = Command::new(exe);
        super::super::proxy::snapshot(id)?.apply(&mut command);
        let status = command
            .arg("--data-dir")
            .arg(data)
            .arg("serve")
            .args(rest)
            .status()?;
        ensure!(
            status.success(),
            "Local connection service stopped with an error"
        );
        return Ok(0);
    }
    let mut menu = Menu::default();
    let local = if command == "plugins" && args.iter().any(|arg| arg == "--package") {
        ensure!(
            args.len() == 4 && args[0] == "install" && args[2] == "--package",
            "Usage: i plugins install NAME --package FILE.zip"
        );
        valid(&args[1])?;
        Some((
            args[1].clone(),
            dunce::canonicalize(&args[3]).context("Local plugin package not found")?,
        ))
    } else {
        None
    };
    let mut backend = Vec::new();
    let line = if command == "plugins" && (args.is_empty() || args == ["list"]) {
        "/plugins".to_owned()
    } else {
        format!("/{command} {}", args.join(" "))
    };
    if args.iter().any(|arg| arg == "--help") {
        println!(
            "i plugins [list|install|enable|disable|update|remove|status|models|logout NAME]\ni plugins serve NAME [--origin URL] [--port PORT]\ni login [chatgpt|claude]\nNative helpers are installed only after permission confirmation. Claude uses Console API billing, not Pro/Max."
        );
        return Ok(0);
    }
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let signal = cancelled.clone();
    ctrlc::set_handler(move || signal.store(true, std::sync::atomic::Ordering::Release))?;
    if let Some((id, file)) = local {
        println!(
            "Install {} from local package {}? This is NOT a verified official release. Native code runs with your user permissions. [y/N]",
            title(&id),
            file.display()
        );
        menu.pending = Some(Pending::LocalConfirm(id, file));
    } else if let Some(message) = menu.handle(&line, &paths, &mut backend, false)? {
        println!("{message}");
    }
    if command == "plugins" && (args.is_empty() || args == ["list"]) {
        return Ok(0);
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        loop {
            let mut line = String::new();
            match std::io::stdin().lock().take(8193).read_line(&mut line) {
                Ok(0) | Err(_) => {
                    let _ = tx.send(None);
                    break;
                }
                Ok(_) => {
                    if tx.send(Some(line)).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let mut queued = std::collections::VecDeque::new();
    let mut eof = false;
    while menu.pending.is_some() || menu.working() {
        if cancelled.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(130);
        }
        if let Some(message) = menu.poll(&paths)? {
            println!("{message}");
        }
        if menu.pending.is_none() && !menu.working() {
            break;
        }
        let next = if !menu.working() && !queued.is_empty() {
            queued.pop_front()
        } else {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Some(line)) => Some(line),
                Ok(None) => {
                    eof = true;
                    None
                }
                Err(_) => None,
            }
        };
        if let Some(line) = next {
            ensure!(line.len() <= 8192, "Menu input is too long");
            if menu.working() && !line.starts_with('/') {
                queued.push_back(line);
                continue;
            }
            if let Some(message) = menu.handle(line.trim(), &paths, &mut backend, false)? {
                println!("{message}");
            }
        } else if eof && queued.is_empty() && !menu.working() {
            println!("[plugin operation cancelled; current connection preserved]");
            break;
        }
        if eof && menu.working() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    Ok(0)
}
