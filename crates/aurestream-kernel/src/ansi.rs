/// Strips ANSI escape sequences (CSI and OSC) while preserving normal UTF-8 text.
pub fn strip_ansi(input: &str) -> String {
    if !input.contains('\x1b') {
        return input.to_owned();
    }

    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            out.push(ch);
            continue;
        }

        match chars.peek().copied() {
            // CSI sequence: ESC [ ... <final byte 0x40..=0x7E>
            Some('[') => {
                chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            // OSC sequence: ESC ] ... (BEL | ESC \)
            Some(']') => {
                chars.next();
                while let Some(c) = chars.next() {
                    if c == '\x07' {
                        break;
                    }
                    if c == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            // Character set designation: ESC ( X, ESC ) X, etc.
            Some('(' | ')' | '*' | '+') => {
                chars.next();
                chars.next();
            }
            // Two-character Fe escape sequence.
            Some('@'..='_') => {
                chars.next();
            }
            Some(_) | None => {}
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_ansi_removes_color_and_compound_sgr() {
        assert_eq!(strip_ansi("\x1b[31merror\x1b[0m"), "error");
        assert_eq!(
            strip_ansi("\x1b[1;33mWARN\x1b[0m \x1b[36m[sing-box]\x1b[0m started"),
            "WARN [sing-box] started"
        );
    }

    #[test]
    fn strip_ansi_preserves_plain_utf8_and_chinese() {
        let text = "配置校验失败：端口 7890 已被占用";
        assert_eq!(strip_ansi(text), text);

        let colored = "\x1b[31m配置校验失败\x1b[0m：端口 \x1b[1;32m7890\x1b[0m 已被占用";
        assert_eq!(strip_ansi(colored), text);
    }

    #[test]
    fn strip_ansi_removes_osc_sequences_with_bel_and_st() {
        assert_eq!(
            strip_ansi("\x1b]0;Window Title\x07hello"),
            "hello"
        );
        assert_eq!(
            strip_ansi("\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\"),
            "link"
        );
    }
}
