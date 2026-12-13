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
        for rows in design::ROWS.chunks(2) {
            output.push_str("  ");
            let lower = rows.get(1).map(|row| row.as_bytes()).unwrap_or_default();
            let mut last_accent = false;
            for (column, upper) in rows[0].bytes().enumerate() {
                let below = lower.get(column).copied().unwrap_or(b'.');
                let accent = color && (upper == b'i' || below == b'i');
                if accent != last_accent {
                    output.push_str(if accent { ACCENT } else { "\x1b[0m" });
                    last_accent = accent;
                }
                output.push(match (upper != b'.', below != b'.') {
                    (true, true) => '\u{2588}',
                    (true, false) => '\u{2580}',
                    (false, true) => '\u{2584}',
                    (false, false) => ' ',
                });
            }
            if last_accent {
                output.push_str("\x1b[0m");
            }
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
