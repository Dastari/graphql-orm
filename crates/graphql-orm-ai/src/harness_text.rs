//! Character checks used by harness configuration and control-plane text.

/// Unicode General Categories Cc (control) and Cf (format).
/// The Cf ranges follow the Unicode 17.0 Derived General Category table.
pub(crate) fn is_control_or_format(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch as u32,
            0x00AD
                | 0x0600..=0x0605
                | 0x061C
                | 0x06DD
                | 0x070F
                | 0x0890..=0x0891
                | 0x08E2
                | 0x180E
                | 0x200B..=0x200F
                | 0x202A..=0x202E
                | 0x2060..=0x2064
                | 0x2066..=0x206F
                | 0xFEFF
                | 0xFFF9..=0xFFFB
                | 0x110BD
                | 0x110CD
                | 0x13430..=0x1343F
                | 0x1BCA0..=0x1BCA3
                | 0x1D173..=0x1D17A
                | 0xE0001
                | 0xE0020..=0xE007F
        )
}

/// Characters refused in configured executable paths, arguments, and versions.
pub(crate) fn is_invalid_command_character(ch: char) -> bool {
    is_control_or_format(ch) || matches!(ch, '\u{2028}' | '\u{2029}')
}
