//! Text of what native programs print: UTF-8 where it is valid, otherwise (on Windows) the OEM
//! code page of the console.

/// The decoder of the OEM code page on Windows; `None` elsewhere, where output is read as
/// UTF-8 only.
pub type OemDecoder = Option<Oem>;

/// An OEM code page: how its bytes are read and which of them start a two-byte character.
#[derive(Debug, Clone, Copy)]
pub struct Oem {
    /// The text of bytes that hold whole characters.
    pub decode: fn(&[u8]) -> String,
    /// Whether a byte is the first half of a two-byte character (CP932, CP936).
    pub is_lead_byte: fn(u8) -> bool,
}

/// The fallback for bytes that are not UTF-8 on this platform.
pub fn oem_decoder() -> OemDecoder {
    #[cfg(windows)]
    let decoder: OemDecoder = Some(Oem {
        decode: windows::oem_text,
        is_lead_byte: windows::is_lead_byte,
    });
    #[cfg(not(windows))]
    let decoder: OemDecoder = None;
    decoder
}

/// The line as UTF-8 when all of it is valid, otherwise what `oem` reads in all of it.
pub fn decode_line(bytes: &[u8], oem: impl Fn(&[u8]) -> String) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => oem(bytes),
    }
}

/// Text of a system tool's output, which `sc.exe` and its neighbours print in the OEM code page.
pub fn console_text(bytes: &[u8]) -> String {
    match oem_decoder() {
        Some(oem) => decode_line(bytes, oem.decode),
        None => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// `text` as the OEM code page of the console writes it; `None` where there is no such code
/// page or it cannot hold the text.
pub fn oem_bytes(text: &str) -> Option<Vec<u8>> {
    #[cfg(windows)]
    let bytes = windows::oem_bytes(text);
    #[cfg(not(windows))]
    let bytes = {
        let _ = text;
        None
    };
    bytes
}

#[cfg(windows)]
mod windows {
    use windows_sys::Win32::Globalization::{
        IsDBCSLeadByteEx, MultiByteToWideChar, WideCharToMultiByte, CP_OEMCP,
    };

    pub(super) fn is_lead_byte(byte: u8) -> bool {
        unsafe { IsDBCSLeadByteEx(CP_OEMCP, byte) != 0 }
    }

    pub(super) fn oem_text(bytes: &[u8]) -> String {
        let lossy = || String::from_utf8_lossy(bytes).into_owned();
        let Ok(len) = i32::try_from(bytes.len()) else {
            return lossy();
        };
        if len == 0 {
            return String::new();
        }
        let needed = unsafe {
            MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0)
        };
        if needed <= 0 {
            return lossy();
        }
        let mut wide = vec![0u16; needed as usize];
        let written = unsafe {
            MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), needed)
        };
        if written <= 0 {
            return lossy();
        }
        String::from_utf16_lossy(&wide[..written as usize])
    }

    pub(super) fn oem_bytes(text: &str) -> Option<Vec<u8>> {
        let wide: Vec<u16> = text.encode_utf16().collect();
        let len = i32::try_from(wide.len()).ok().filter(|&len| len > 0)?;
        let write = |out: *mut u8, size: i32| unsafe {
            WideCharToMultiByte(
                CP_OEMCP,
                0,
                wide.as_ptr(),
                len,
                out,
                size,
                std::ptr::null(),
                std::ptr::null_mut(),
            )
        };
        let needed = write(std::ptr::null_mut(), 0);
        if needed <= 0 {
            return None;
        }
        let mut bytes = vec![0u8; needed as usize];
        let written = write(bytes.as_mut_ptr(), needed);
        if written <= 0 {
            return None;
        }
        bytes.truncate(written as usize);
        (oem_text(&bytes) == text).then_some(bytes)
    }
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
