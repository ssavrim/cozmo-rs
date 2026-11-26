//! Firmware debug string tables and bounded printf-style argument formatting.
use serde_json::Value;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Debug,
    Info,
    Warning,
    Error,
    Critical,
}
pub fn log_level(level: i32) -> LogLevel {
    match level {
        1 | 2 => LogLevel::Debug,
        3 => LogLevel::Info,
        4 => LogLevel::Warning,
        5 => LogLevel::Error,
        6 => LogLevel::Critical,
        _ => LogLevel::Debug,
    }
}
pub fn get_debug_message(name_id: i32, format_id: i32, args: &[u32]) -> Option<String> {
    let tables: Value =
        serde_json::from_str(include_str!("../protocol/debug_strings.json")).ok()?;
    let name = tables["ROBOT_NAME_IDS"][name_id.to_string()]
        .as_str()
        .unwrap_or("");
    let row = &tables["ROBOT_FORMAT_IDS"][format_id.to_string()];
    let format = row[0].as_str().unwrap_or("");
    if row[1].as_u64().is_some_and(|n| n as usize != args.len()) {
        return None;
    }
    let mut output = String::new();
    let mut chars = format.chars().peekable();
    let mut index = 0;
    while let Some(c) = chars.next() {
        if c != '%' {
            output.push(c);
            continue;
        }
        if chars.peek() == Some(&'%') {
            chars.next();
            output.push('%');
            continue;
        }
        let mut spec = String::new();
        let mut kind = None;
        for c in chars.by_ref() {
            if "diuxXofFeEgGcs".contains(c) {
                kind = Some(c);
                break;
            }
            spec.push(c);
        }
        let value = *args.get(index)?;
        index += 1;
        let digits: String = spec.chars().filter(char::is_ascii_digit).collect();
        let width = digits.parse::<usize>().unwrap_or(0).min(128);
        let text = match kind? {
            'x' => format!("{value:x}"),
            'X' => format!("{value:X}"),
            'o' => format!("{value:o}"),
            'd' | 'i' => format!("{}", value as i32),
            'u' => value.to_string(),
            'c' => char::from_u32(value).unwrap_or('?').to_string(),
            'f' | 'F' | 'e' | 'E' | 'g' | 'G' => format!("{}", f32::from_bits(value)),
            's' => format!("0x{value:08x}"),
            _ => return None,
        };
        if width > text.len() {
            output.extend(std::iter::repeat_n(
                if spec.starts_with('0') { '0' } else { ' ' },
                width - text.len(),
            ));
        }
        output.push_str(&text);
    }
    Some(if name.is_empty() {
        output
    } else if output.is_empty() {
        name.into()
    } else {
        format!("{name}: {output}")
    })
}
