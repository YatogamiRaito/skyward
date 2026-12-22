//! What an ext4 filesystem says of how it was left, read from the device
//! before anything mounts it.

use anyhow::{ensure, Result};

/// How much of the device's start [`left_whole`] is given.
pub const HEAD: usize = 2048;

/// Refuse unless the ext4 filesystem whose device starts with `head` was
/// let go of whole: unmounted, with no error noted and no journal left to
/// replay. One that was not is the phone's own system's to put right.
pub fn left_whole(head: &[u8]) -> Result<()> {
    const AT: usize = 1024;
    const MAGIC: u16 = 0xEF53;
    const UNMOUNTED: u16 = 1;
    const ERRORS: u16 = 2;
    const TO_REPLAY: u32 = 4;
    ensure!(head.len() >= HEAD, "{} bytes hold no ext4 header", head.len());
    let short = |at: usize| u16::from_le_bytes([head[AT + at], head[AT + at + 1]]);
    ensure!(short(0x38) == MAGIC, "it holds no ext4 filesystem");
    let state = short(0x3A);
    ensure!(state & ERRORS == 0, "its filesystem notes an error");
    let features = u32::from_le_bytes(head[AT + 0x60..AT + 0x64].try_into().expect("four bytes"));
    ensure!(state & UNMOUNTED != 0 && features & TO_REPLAY == 0, "it was not unmounted when the phone last went off");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_filesystem_unmounted_without_an_error_is_whole() {
        let head = |magic: u16, state: u16, features: u32| {
            let mut head = vec![0u8; HEAD];
            head[1024 + 0x38..1024 + 0x3A].copy_from_slice(&magic.to_le_bytes());
            head[1024 + 0x3A..1024 + 0x3C].copy_from_slice(&state.to_le_bytes());
            head[1024 + 0x60..1024 + 0x64].copy_from_slice(&features.to_le_bytes());
            head
        };
        left_whole(&head(0xEF53, 1, 0x242)).unwrap();
        for (magic, state, features, why) in [(0, 1, 0, "no ext4"), (0xEF53, 3, 0, "an error"), (0xEF53, 1, 0x246, "a journal"), (0xEF53, 0, 0x242, "mounted")] {
            assert!(left_whole(&head(magic, state, features)).is_err(), "{why}");
        }
        assert!(left_whole(&[0; 100]).is_err());
    }
}
