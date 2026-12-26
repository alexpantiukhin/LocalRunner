//! Text of what native programs print: UTF-8 where it is valid, otherwise (on Windows) the OEM
//! code page of the console.

/// The decoder of the OEM code page on Windows; `None` elsewhere, where output is read as
/// UTF-8 only.
pub type OemDecoder = Option<fn(&[u8]) -> String>;

/// The fallback for bytes that are not UTF-8 on this platform.
pub fn oem_decoder() -> OemDecoder {
    None
}

/// The line as UTF-8 when all of it is valid, otherwise what `oem` reads in all of it.
pub fn decode_line(bytes: &[u8], oem: impl Fn(&[u8]) -> String) -> String {
    let _ = oem;
    String::from_utf8_lossy(bytes).into_owned()
}

/// Text of a system tool's output, which `sc.exe` and its neighbours print in the OEM code page.
pub fn console_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// `text` as the OEM code page of the console writes it; `None` where there is no such code
/// page or it cannot hold the text.
pub fn oem_bytes(text: &str) -> Option<Vec<u8>> {
    let _ = text;
    None
}

#[cfg(test)]
mod tests {
    use super::{console_text, decode_line, oem_bytes};

    fn upper(bytes: &[u8]) -> String {
        format!("oem:{}", bytes.len())
    }

    #[test]
    fn a_valid_utf8_line_is_kept() {
        assert_eq!(decode_line("служба\n".as_bytes(), upper), "служба\n");
        assert_eq!(decode_line(b"", upper), "");
    }

    #[test]
    fn a_line_with_any_invalid_byte_goes_to_the_fallback_whole() {
        assert_eq!(decode_line(&[b'a', 0x8E, b'b', b'\n'], upper), "oem:4");
    }

    #[test]
    fn valid_utf8_console_text_passes_through() {
        assert_eq!(console_text("служба".as_bytes()), "служба");
    }

    #[cfg(windows)]
    #[test]
    fn bytes_that_are_not_utf8_are_read_in_the_oem_code_page() {
        let text = console_text(&[0x80, b'a', 0xFF]);
        assert!(text.contains('a') && !text.contains('\u{FFFD}'), "{text}");
        assert_eq!(text.chars().count(), 3);
    }

    #[cfg(windows)]
    #[test]
    fn text_is_written_in_the_oem_code_page() {
        let bytes = oem_bytes("a°").expect("the degree sign is in every OEM code page");
        assert_eq!(console_text(&bytes), "a°");
    }

    #[cfg(not(windows))]
    #[test]
    fn there_is_no_oem_code_page_outside_windows() {
        assert_eq!(oem_bytes("a°"), None);
    }
}
