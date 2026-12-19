//! Optional presentation plugin. Never included in the model prompt or core budget.
use super::design;

pub fn render(color: bool, ascii: bool) -> String {
    const ACCENT: &str = "\x1b[38;2;56;203;203m";
    let mut output = String::from("\n");
    if ascii {
        for row in design::ROWS {
            output.push_str("  ");
            output.extend(
                row.chars()
                    .map(|pixel| if pixel == '.' { ' ' } else { pixel }),
            );
            output.push('\n');
        }
    } else {
        for &(left, accent, right) in design::MARK {
            output.push_str("  ");
            output.push_str(left);
            if color && !accent.is_empty() {
                output.push_str(ACCENT);
                output.push_str(accent);
                output.push_str("\x1b[0m");
            } else {
                output.push_str(accent);
            }
            output.push_str(right);
            output.push('\n');
        }
    }
    output.push_str("\n  lninl / i\n  Small core. Your tools. Your model.\n\n");
    output
}
pub fn svg() -> String {
    include_str!("../../assets/lninl.svg").to_owned()
}
pub fn banner() -> String {
    use std::io::IsTerminal;
    let logo = render(
        std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none(),
        false,
    );
    if let Some(version) = super::HOST_VERSION.get() {
        format!(
            "{}\n  {}\n",
            logo.trim_end_matches('\n'),
            super::build_version(version)
        )
    } else {
        logo
    }
}

pub fn welcome(color: bool) -> String {
    let version = super::HOST_VERSION.get().copied().unwrap_or("");
    let mut rows = Vec::new();
    for (left, middle, right, detail) in [
        ("█       ", "▄", "       █", format!("i {version}")),
        ("█ ▗▄█▄▖ ", "▄", " ▗▄█▄▖ █", String::new()),
        ("█ █   █ ", "█", " █   █ █", "/resume  History".into()),
        ("      ▄ ", " ", " ▄      ", "/help    Commands".into()),
        ("       ▝", "▀", "▘       ", String::new()),
    ] {
        let line = if color && left.starts_with('█') {
            format!("  {left}\x1b[38;2;56;203;203m{middle}\x1b[0m{right}    {detail}")
        } else {
            format!("  {left}{middle}{right}    {detail}")
        };
        rows.push(line.trim_end().to_owned());
    }
    rows.join("\n")
}
