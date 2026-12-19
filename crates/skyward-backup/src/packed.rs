//! A backup as one file, for a computer to keep: a tar of the backup's
//! folder, made as it is sent, and read where it lies without being
//! unpacked. Unpacked, it is the folder a USB drive keeps the backup in, and
//! that folder packed with any tar reads here.

use crate::store::{Shelf, Shelved};
use crate::{Manifest, MANIFEST};
use anyhow::{ensure, Context, Result};
use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::Mutex;

/// What a packed backup's name ends in.
pub const EXTENSION: &str = "tar";

/// The most one of its files holds. A tar says how long a file is before
/// it, and how well a part compresses is not known before, so each file
/// waits in memory until it is whole.
pub const FILE_BYTES: u64 = 64 << 20;

/// What a tar is made of blocks of.
const BLOCK: usize = 512;

/// Packs a backup into `out` as it is made, its files in a folder.
pub struct Packer<W> {
    out: W,
    folder: String,
    made: i64,
    limit: u64,
    /// The file begun last, and what it holds so far.
    name: String,
    held: Vec<u8>,
}

impl<W: Write> Packer<W> {
    /// Begin one whose files are in the folder `folder`, made at `made` in
    /// Unix seconds.
    pub fn new(out: W, folder: &str, made: i64) -> Packer<W> {
        Packer { out, folder: folder.into(), made, limit: FILE_BYTES, name: String::new(), held: Vec::new() }
    }

    /// End it, all its files on it, and give what it went into.
    pub fn finish(mut self) -> io::Result<W> {
        self.out.write_all(&[0; 2 * BLOCK])?;
        self.out.flush()?;
        Ok(self.out)
    }
}

impl<W: Write> Shelf for Packer<W> {
    fn limit(&self) -> u64 {
        self.limit
    }

    fn begin(&mut self, name: &str) -> io::Result<()> {
        self.name = name.into();
        self.held.clear();
        Ok(())
    }

    fn put(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.held.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn end(&mut self) -> io::Result<()> {
        let mut header = tar::Header::new_ustar();
        header.set_path(format!("{}/{}", self.folder, self.name))?;
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(self.held.len() as u64);
        header.set_mode(0o644);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(self.made.max(0) as u64);
        header.set_cksum();
        self.out.write_all(header.as_bytes())?;
        self.out.write_all(&self.held)?;
        let over = self.held.len() % BLOCK;
        if over > 0 {
            self.out.write_all(&[0; BLOCK][over..])?;
        }
        Ok(())
    }
}

/// Where a file lies in a packed backup, and the bytes it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Lies {
    at: u64,
    len: u64,
}

/// A packed backup, read where it lies.
pub struct Packed<R> {
    from: Mutex<R>,
    /// Its files, by their names in the backup's folder.
    files: BTreeMap<String, Lies>,
    manifest: Manifest,
}

impl<R: Read + Seek + Send> Packed<R> {
    /// Find what `from` holds: going from one file's header to the next, to
    /// the manifest, the last file put in. One cut short as it came to the
    /// computer has none.
    pub fn read(mut from: R) -> Result<Packed<R>> {
        let mut found: BTreeMap<String, Lies> = BTreeMap::new();
        {
            let mut archive = tar::Archive::new(&mut from);
            for entry in archive.entries_with_seek().context("read the tar")? {
                let entry = entry.context("this file is not a backup Skyward made, or it is damaged")?;
                if entry.header().entry_type().is_file() {
                    let path = entry.path().context("read the name of a file in the tar")?.to_string_lossy().replace('\\', "/");
                    found.insert(path.trim_start_matches("./").into(), Lies { at: entry.raw_file_position(), len: entry.size() });
                }
            }
        }
        // The folder is called what the backup is, whoever packed it.
        let of = found.keys().find_map(|path| match path.rsplit_once('/') {
            Some((folder, MANIFEST)) => Some(format!("{folder}/")),
            None if path == MANIFEST => Some(String::new()),
            _ => None,
        });
        let of = of.with_context(|| format!("this file holds no {MANIFEST}, which comes last: the backup did not come to the computer whole"))?;
        let files: BTreeMap<String, Lies> = found.into_iter().filter_map(|(path, lies)| Some((path.strip_prefix(&of)?.to_string(), lies))).collect();
        let lies = files[MANIFEST];
        ensure!(lies.len <= 16 << 20, "a {MANIFEST} of {} bytes", lies.len);
        let mut text = vec![0; lies.len as usize];
        from.seek(SeekFrom::Start(lies.at)).and_then(|_| from.read_exact(&mut text)).with_context(|| format!("read {MANIFEST}"))?;
        let manifest = Manifest::parse(&String::from_utf8(text).with_context(|| format!("read {MANIFEST}"))?, MANIFEST)?;
        for item in &manifest.items {
            let held: Option<u64> = item.stored.files.iter().map(|name| files.get(name).map(|lies| lies.len)).sum();
            ensure!(held == Some(item.stored.stored), "the files of {} are not all in the backup: {held:?} bytes of {}", item.name, item.stored.stored);
        }
        Ok(Packed { from: Mutex::new(from), files, manifest })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// What it is read from, once it is done with.
    pub fn into_inner(self) -> R {
        self.from.into_inner().expect("nothing panics while it reads")
    }
}

impl<R: Read + Seek + Send> Shelved for Packed<R> {
    fn open(&self, name: &str) -> io::Result<Box<dyn Read + Send + '_>> {
        let lies = *self.files.get(name).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("the backup holds no {name}")))?;
        Ok(Box::new(Within { from: &self.from, at: lies.at, left: lies.len }))
    }
}

/// One file of a packed backup, read where it lies.
struct Within<'a, R> {
    from: &'a Mutex<R>,
    at: u64,
    left: u64,
}

impl<R: Read + Seek> Read for Within<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let most = self.left.min(buf.len() as u64) as usize;
        if most == 0 {
            return Ok(0);
        }
        let mut from = self.from.lock().expect("nothing panics while it reads");
        from.seek(SeekFrom::Start(self.at))?;
        let n = from.read(&mut buf[..most])?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the backup ends before its file does"));
        }
        self.at += n as u64;
        self.left -= n as u64;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Folder, Reader, Writer};
    use crate::{Item, Part, FORMAT};
    use skyward_files::Ownership;
    use std::io::Cursor;
    use std::path::Path;

    fn held(seed: usize, n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * seed % 253) as u8 ^ (i / 1009) as u8).collect()
    }

    /// A backup of three parts put on `shelf`: plain, compressed, and one
    /// that holds nothing.
    fn put(shelf: &mut dyn Shelf) -> Manifest {
        let mut items = Vec::new();
        for (name, bytes, compress) in [("boot", held(3, 2_500), false), ("userdata", held(7, 9_000), true), ("fsc", Vec::new(), true)] {
            let mut w = Writer::create(shelf, &format!("{name}.img"), compress);
            w.write_all(&bytes).unwrap();
            items.push(Item { part: Part::Boot, name: name.into(), stored: w.finish().unwrap(), unread: Vec::new() });
        }
        let manifest = Manifest {
            format: FORMAT,
            device: "r8q".into(),
            made: 1_766_000_000,
            slot: String::new(),
            system: None,
            android: None,
            data_key: None,
            name: Some("önce".into()),
            note: None,
            whole: None,
            phone: None,
            items,
        };
        manifest.write(shelf).unwrap();
        manifest
    }

    fn pack() -> (Vec<u8>, Manifest) {
        let mut packer = Packer { limit: 1_000, ..Packer::new(Vec::new(), "2026-12-17_15-30-00", 1_766_000_000) };
        let manifest = put(&mut packer);
        (packer.finish().unwrap(), manifest)
    }

    /// Whether every part of the backup `from` holds is what was put in.
    fn whole(from: &dyn Shelved, manifest: &Manifest) {
        for (item, bytes) in manifest.items.iter().zip([held(3, 2_500), held(7, 9_000), Vec::new()]) {
            let mut r = Reader::open(from, &item.stored);
            let mut back = Vec::new();
            r.read_to_end(&mut back).unwrap();
            assert!(back == bytes, "{}", item.name);
            r.check(&item.stored).unwrap();
        }
    }

    #[test]
    fn a_backup_packed_as_it_is_made_reads_where_it_lies() {
        let (file, manifest) = pack();
        assert_eq!(file.len() % BLOCK, 0);
        let packed = Packed::read(Cursor::new(&file)).unwrap();
        assert_eq!(packed.manifest(), &manifest);
        assert_eq!(manifest.items[0].stored.files, ["boot.img.000", "boot.img.001", "boot.img.002"]);
        whole(&packed, &manifest);
        assert!(packed.open("recovery.img.000").is_err());
        // Read two at once, each goes on from where it was.
        let (mut a, mut b) = (packed.open("boot.img.000").unwrap(), packed.open("boot.img.001").unwrap());
        let (mut x, mut y) = ([0u8; 600], [0u8; 1_000]);
        a.read_exact(&mut x).unwrap();
        b.read_exact(&mut y).unwrap();
        let mut rest = Vec::new();
        a.read_to_end(&mut rest).unwrap();
        assert!([&x[..], &rest, &y].concat() == held(3, 2_500)[..2_000]);
    }

    #[test]
    fn unpacked_it_is_the_folder_a_drive_keeps_and_that_folder_packed_reads_here() {
        let at = std::env::temp_dir().join(format!("skyward-packed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&at);
        std::fs::create_dir_all(&at).unwrap();
        let (file, manifest) = pack();
        tar::Archive::new(Cursor::new(&file)).unpack(&at).unwrap();
        let folder = at.join("2026-12-17_15-30-00");
        assert_eq!(Manifest::read(&folder).unwrap(), manifest);
        whole(&folder, &manifest);
        // As a computer's own tar packs it: the folder itself with it, and
        // the manifest wherever its name puts it.
        let drive = at.join("drive");
        std::fs::create_dir_all(&drive).unwrap();
        let kept = put(&mut Folder::new(&drive, Ownership::Kept));
        for top in ["before", "./before", "."] {
            let mut builder = tar::Builder::new(Vec::new());
            builder.append_dir_all(top, &drive).unwrap();
            let packed = Packed::read(Cursor::new(builder.into_inner().unwrap())).unwrap();
            assert_eq!(packed.manifest(), &kept, "{top}");
            whole(&packed, &kept);
        }
        std::fs::remove_dir_all(&at).unwrap();
        assert!(!Path::new(&at).exists());
    }

    #[test]
    fn one_cut_short_anywhere_is_no_backup() {
        let (file, _) = pack();
        let end = file.len();
        let manifest_at = (0..end / BLOCK).rev().map(|k| k * BLOCK).find(|&k| file[k..].starts_with(b"2026-12-17_15-30-00/backup.toml")).unwrap();
        for cut in [0, 1, 511, 512, 700, 1_536, 4_096, manifest_at, manifest_at + 100, manifest_at + BLOCK, manifest_at + BLOCK + 20] {
            let why = Packed::read(Cursor::new(&file[..cut])).err().unwrap_or_else(|| panic!("cut at {cut} of {end}"));
            assert!(!format!("{why:#}").is_empty());
        }
        // All of the manifest there, only the end of the tar is missing.
        Packed::read(Cursor::new(&file[..end - 2 * BLOCK])).unwrap();
        let why = Packed::read(Cursor::new(&file[..4_096])).err().unwrap();
        assert!(format!("{why:#}").contains("did not come to the computer whole"), "{why:#}");
        let why = Packed::read(Cursor::new(&b"PK\x03\x04 a package, and no backup".repeat(100))).err().unwrap();
        assert!(format!("{why:#}").contains("not a backup"), "{why:#}");
    }

    #[test]
    fn one_with_a_file_gone_or_a_bit_changed_is_told() {
        let (file, manifest) = pack();
        let mut gone = file.clone();
        let at = gone.windows(12).position(|w| w == b"boot.img.001").unwrap();
        gone[at + 11] = b'9';
        let header = at - "2026-12-17_15-30-00/".len();
        let mut h = tar::Header::from_byte_slice(&gone[header..header + BLOCK]).clone();
        h.set_cksum();
        gone[header..header + BLOCK].copy_from_slice(h.as_bytes());
        let why = Packed::read(Cursor::new(&gone)).err().unwrap();
        assert!(format!("{why:#}").contains("files of boot are not all"), "{why:#}");
        let mut changed = file.clone();
        changed[BLOCK + 10] ^= 1;
        let packed = Packed::read(Cursor::new(&changed)).unwrap();
        let mut r = Reader::open(&packed, &manifest.items[0].stored);
        io::copy(&mut r, &mut io::sink()).unwrap();
        assert!(r.check(&manifest.items[0].stored).is_err());
    }
}
