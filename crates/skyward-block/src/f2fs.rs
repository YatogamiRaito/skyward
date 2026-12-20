//! Whether a device reads as the f2fs filesystem it was written as, checked
//! before anything mounts it: its superblock, and a checkpoint whose
//! checksum holds. The checkpoint lies megabytes into the device, so a
//! partition decrypted under a key, a cipher or a sector numbering other
//! than the ones it was encrypted under, which may still read its first
//! block right, reads it as noise and is turned down.
//!
//! Layouts from the kernel's `include/linux/f2fs_fs.h`; the checksum is the
//! one the kernel's `f2fs_crc32` and f2fs-tools' `f2fs_cal_crc32` compute.

use anyhow::{bail, ensure, Context, Result};
use std::path::Path;

/// The superblock's mark, where it lies in the first block, and the one
/// block size the kernel takes.
pub const MAGIC: u32 = 0xF2F5_2010;
const SUPER_OFFSET: usize = 1024;
const BLOCK: usize = 4096;
const LOG_BLOCK: u32 = 12;

/// Fields of the superblock, by their offset in it.
const SB_LOG_BLOCKSIZE: usize = 16;
const SB_LOG_BLOCKS_PER_SEG: usize = 20;
const SB_CP_BLKADDR: usize = 76;

/// Where a checkpoint says its checksum is, and the furthest it may be.
const CP_CHECKSUM_OFFSET: usize = 164;
const CP_CHKSUM_LAST: usize = 4092;

/// The most blocks a segment has: 2 MiB of 4 KiB blocks.
const MOST_LOG_BLOCKS_PER_SEG: u32 = 9;

/// The checksum f2fs writes: CRC-32 as little-endian bits, from `seed`,
/// with neither end inverted.
pub fn crc32(seed: u32, data: &[u8]) -> u32 {
    let mut crc = seed;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 != 0 { 0xEDB8_8320 } else { 0 };
        }
    }
    crc
}

/// Where the checkpoints are, as a superblock says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// The block the first checkpoint starts at; the second starts a
    /// segment on.
    pub checkpoint: u64,
    pub blocks_per_segment: u64,
}

/// Read the superblock in a block that holds one at f2fs's offset.
pub fn superblock(block: &[u8]) -> Result<Layout> {
    ensure!(block.len() >= BLOCK, "a block of {} bytes", block.len());
    let sb = &block[SUPER_OFFSET..];
    let word = |at: usize| u32::from_le_bytes(sb[at..at + 4].try_into().expect("four bytes"));
    ensure!(word(0) == MAGIC, "no f2fs superblock: {:#010x} where {MAGIC:#010x} is", word(0));
    ensure!(word(SB_LOG_BLOCKSIZE) == LOG_BLOCK, "a block of 2^{} bytes", word(SB_LOG_BLOCKSIZE));
    let per_segment = word(SB_LOG_BLOCKS_PER_SEG);
    ensure!(per_segment <= MOST_LOG_BLOCKS_PER_SEG, "segments of 2^{per_segment} blocks");
    let checkpoint = word(SB_CP_BLKADDR);
    ensure!(checkpoint > 0, "the checkpoint is said to start at block 0");
    Ok(Layout { checkpoint: u64::from(checkpoint), blocks_per_segment: 1 << per_segment })
}

/// Whether a checkpoint's checksum holds over the bytes before it.
pub fn checkpoint_holds(block: &[u8]) -> bool {
    if block.len() < BLOCK {
        return false;
    }
    let at = u32::from_le_bytes(block[CP_CHECKSUM_OFFSET..CP_CHECKSUM_OFFSET + 4].try_into().expect("four bytes")) as usize;
    if !(CP_CHECKSUM_OFFSET + 4..=CP_CHKSUM_LAST).contains(&at) {
        return false;
    }
    let stored = u32::from_le_bytes(block[at..at + 4].try_into().expect("four bytes"));
    crc32(MAGIC, &block[..at]) == stored
}

/// Check that `device` reads as an f2fs filesystem: a superblock in its
/// first block or the copy in its second, and at least one of the two
/// checkpoints whose checksum holds. Only reads.
pub fn verify(device: &Path) -> Result<()> {
    use std::os::unix::fs::FileExt;
    let file = std::fs::File::open(device).with_context(|| format!("open {} to read", device.display()))?;
    let block = |n: u64| -> Result<Vec<u8>> {
        let mut out = vec![0u8; BLOCK];
        file.read_exact_at(&mut out, n * BLOCK as u64).with_context(|| format!("read block {n} of {}", device.display()))?;
        Ok(out)
    };
    let layout = match superblock(&block(0)?) {
        Ok(layout) => layout,
        Err(first) => superblock(&block(1)?).map_err(|second| first.context(format!("nor in its copy: {second:#}")))?,
    };
    for n in [layout.checkpoint, layout.checkpoint + layout.blocks_per_segment] {
        if checkpoint_holds(&block(n)?) {
            return Ok(());
        }
    }
    bail!(
        "{} has an f2fs superblock, but neither checkpoint (blocks {} and {}) checks out: it is not read the way it was written",
        device.display(),
        layout.checkpoint,
        layout.checkpoint + layout.blocks_per_segment
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first_block(checkpoint: u32) -> Vec<u8> {
        let mut b = vec![0u8; BLOCK];
        b[SUPER_OFFSET..SUPER_OFFSET + 4].copy_from_slice(&MAGIC.to_le_bytes());
        b[SUPER_OFFSET + SB_LOG_BLOCKSIZE..][..4].copy_from_slice(&12u32.to_le_bytes());
        b[SUPER_OFFSET + SB_LOG_BLOCKS_PER_SEG..][..4].copy_from_slice(&9u32.to_le_bytes());
        b[SUPER_OFFSET + SB_CP_BLKADDR..][..4].copy_from_slice(&checkpoint.to_le_bytes());
        b
    }

    fn checkpoint(version: u64) -> Vec<u8> {
        let mut b = vec![0u8; BLOCK];
        b[0..8].copy_from_slice(&version.to_le_bytes());
        b[CP_CHECKSUM_OFFSET..CP_CHECKSUM_OFFSET + 4].copy_from_slice(&(CP_CHKSUM_LAST as u32).to_le_bytes());
        let crc = crc32(MAGIC, &b[..CP_CHKSUM_LAST]);
        b[CP_CHKSUM_LAST..].copy_from_slice(&crc.to_le_bytes());
        b
    }

    #[test]
    fn the_checksum_is_crc32_with_no_end_inverted() {
        // The standard CRC-32 of "123456789" is 0xcbf43926, computed from
        // all ones and inverted at the end: the same register with neither.
        assert_eq!(!crc32(!0, b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(MAGIC, &[]), MAGIC);
    }

    #[test]
    fn the_superblock_says_where_the_checkpoints_are() {
        // As measured on the Galaxy S20 FE's data partition: blocks of 4 KiB,
        // segments of 512 blocks, the checkpoints at blocks 512 and 1024.
        assert_eq!(superblock(&first_block(512)).unwrap(), Layout { checkpoint: 512, blocks_per_segment: 512 });
        let mut noise = first_block(512);
        noise[SUPER_OFFSET] ^= 1;
        assert!(superblock(&noise).is_err());
        assert!(superblock(&first_block(0)).is_err());
        let mut big = first_block(512);
        big[SUPER_OFFSET + SB_LOG_BLOCKSIZE] = 13;
        assert!(superblock(&big).is_err());
    }

    #[test]
    fn a_checkpoint_holds_only_where_its_checksum_does() {
        assert!(checkpoint_holds(&checkpoint(7)));
        let mut changed = checkpoint(7);
        changed[100] ^= 0x40;
        assert!(!checkpoint_holds(&changed), "one bit changed");
        let mut misplaced = checkpoint(7);
        misplaced[CP_CHECKSUM_OFFSET..CP_CHECKSUM_OFFSET + 4].copy_from_slice(&5000u32.to_le_bytes());
        assert!(!checkpoint_holds(&misplaced), "a checksum said to be past the block");
        assert!(!checkpoint_holds(&[0u8; BLOCK]), "a block of nothing");
        assert!(!checkpoint_holds(&checkpoint(7)[..100]));
    }

    #[test]
    fn a_device_is_verified_by_a_checkpoint_far_from_its_first_block() {
        let dir = std::env::temp_dir().join(format!("skyward-f2fs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let image = dir.join("data.img");
        let mut raw = vec![0u8; BLOCK * 1100];
        raw[..BLOCK].copy_from_slice(&first_block(512));
        std::fs::write(&image, &raw).unwrap();
        assert!(verify(&image).is_err(), "a superblock and no checkpoint");
        raw[1024 * BLOCK..1025 * BLOCK].copy_from_slice(&checkpoint(9));
        std::fs::write(&image, &raw).unwrap();
        verify(&image).expect("the second checkpoint holds");
        // A first block that reads right over blocks that read as noise, as
        // a sector numbering other than the one written gives.
        raw[1024 * BLOCK + 200] ^= 0xff;
        std::fs::write(&image, &raw).unwrap();
        assert!(verify(&image).is_err());
        // The superblock's copy in the second block stands in for the first.
        let mut copy = vec![0u8; BLOCK * 1100];
        copy[BLOCK..2 * BLOCK].copy_from_slice(&first_block(512));
        copy[512 * BLOCK..513 * BLOCK].copy_from_slice(&checkpoint(3));
        std::fs::write(&image, &copy).unwrap();
        verify(&image).expect("the copy of the superblock and the first checkpoint");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
