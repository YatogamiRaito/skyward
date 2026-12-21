//! Android boot images with header version 0 to 4, and the newc archives
//! their ramdisks are: read, changed and written again, by the image packer
//! on a computer and by the recovery on the phone.

mod image;
mod ramdisk;

pub use abootimg_oxide::OsVersionPatch;
pub use image::{os_version_patch_of, BootImage};
pub use ramdisk::{lz4_legacy, Compression, Entry, Ramdisk};
