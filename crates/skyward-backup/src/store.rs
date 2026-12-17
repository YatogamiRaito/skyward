//! The files a part of a backup is kept in: what the part holds, compressed
//! or not, cut into files of a size every filesystem a backup may go to
//! takes, with a digest of what it holds to check it by.

use anyhow::{ensure, Context, Result};
use lz4_flex::frame::{BlockSize, FrameDecoder, FrameEncoder, FrameInfo};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use skyward_files::Ownership;
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};

/// The most one file holds: FAT, which USB drives often hold, takes no file
/// of 4 GiB or more.
pub const FILE_BYTES: u64 = 1 << 30;

/// A part as its files keep it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stored {
    /// The files, in order, in the backup's folder.
    pub files: Vec<String>,
    /// The bytes the part holds, and the bytes its files take.
    pub size: u64,
    pub stored: u64,
    pub compressed: bool,
    /// The SHA-256 of what the part holds, in hex.
    pub sha256: String,
}

/// Where the files of a backup being made go, one after another.
pub trait Shelf {
    /// The most one file holds.
    fn limit(&self) -> u64;

    /// Begin the file `name`; the one before it has ended.
    fn begin(&mut self, name: &str) -> io::Result<()>;

    /// Put `bytes` into the file begun last, as many as go at once.
    fn put(&mut self, bytes: &[u8]) -> io::Result<usize>;

    /// The file begun last is whole, and kept for good.
    fn end(&mut self) -> io::Result<()>;

    /// Put `text` on it as the file `name`.
    fn put_text(&mut self, name: &str, text: &str) -> io::Result<()> {
        self.begin(name)?;
        let mut left = text.as_bytes();
        while !left.is_empty() {
            match self.put(left)? {
                0 => return Err(io::ErrorKind::WriteZero.into()),
                n => left = &left[n..],
            }
        }
        self.end()
    }
}

/// Where the files of a backup made are read from.
pub trait Shelved {
    /// The file `name`, from its start.
    fn open(&self, name: &str) -> io::Result<Box<dyn Read + Send + '_>>;
}

/// A backup's files in a folder of their own, each given what `ownership`
/// says and written to the storage as it ends.
pub struct Folder {
    at: PathBuf,
    ownership: Ownership,
    limit: u64,
    open: Option<File>,
}

impl Folder {
    pub fn new(at: &Path, ownership: Ownership) -> Folder {
        Folder { at: at.to_path_buf(), ownership, limit: FILE_BYTES, open: None }
    }
}

impl Shelf for Folder {
    fn limit(&self) -> u64 {
        self.limit
    }

    fn begin(&mut self, name: &str) -> io::Result<()> {
        self.open = Some(skyward_files::make_file(&self.at.join(name), self.ownership).map_err(io::Error::other)?);
        Ok(())
    }

    fn put(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.open.as_mut().expect("a file was begun").write(bytes)
    }

    fn end(&mut self) -> io::Result<()> {
        self.open.take().expect("a file was begun").sync_all()
    }
}

/// The folder of a backup made.
impl Shelved for PathBuf {
    fn open(&self, name: &str) -> io::Result<Box<dyn Read + Send + '_>> {
        let path = self.join(name);
        let file = File::open(&path).map_err(|e| io::Error::new(e.kind(), format!("open {}: {e}", path.display())))?;
        Ok(Box::new(file))
    }
}

/// The files of one part, named `<name>.000` on, each cut at the most one
/// holds on its shelf.
struct Files<'a> {
    shelf: &'a mut dyn Shelf,
    name: String,
    limit: u64,
    begun: bool,
    in_open: u64,
    names: Vec<String>,
    written: u64,
}

impl Files<'_> {
    /// End the file begun last, and begin the next one.
    fn next(&mut self) -> io::Result<()> {
        self.end()?;
        let name = format!("{}.{:03}", self.name, self.names.len());
        self.shelf.begin(&name)?;
        self.names.push(name);
        self.begun = true;
        self.in_open = 0;
        Ok(())
    }

    fn end(&mut self) -> io::Result<()> {
        match std::mem::take(&mut self.begun) {
            true => self.shelf.end(),
            false => Ok(()),
        }
    }

    /// End the last file, and give the names of the files with the bytes in
    /// them all. A part that holds nothing has a file as well.
    fn finish(mut self) -> io::Result<(Vec<String>, u64)> {
        if self.names.is_empty() {
            self.next()?;
        }
        self.end()?;
        Ok((self.names, self.written))
    }
}

impl Write for Files<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !self.begun || self.in_open == self.limit {
            self.next()?;
        }
        let room = (self.limit - self.in_open).min(buf.len() as u64) as usize;
        let n = self.shelf.put(&buf[..room])?;
        self.in_open += n as u64;
        self.written += n as u64;
        Ok(n)
    }

    /// Each file is written out as it ends.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

enum Sink<'a> {
    Plain(Files<'a>),
    Lz4(FrameEncoder<Files<'a>>),
}

/// A part being written to its files.
pub struct Writer<'a> {
    sink: Sink<'a>,
    digest: Sha256,
    size: u64,
}

impl<'a> Writer<'a> {
    /// Begin the part called `name` among the backup's files on `shelf`.
    pub fn create(shelf: &'a mut dyn Shelf, name: &str, compress: bool) -> Writer<'a> {
        let limit = shelf.limit();
        let files = Files { shelf, name: name.into(), limit, begun: false, in_open: 0, names: Vec::new(), written: 0 };
        let sink = match compress {
            true => {
                let info = FrameInfo::new().block_size(BlockSize::Max4MB).content_checksum(true);
                Sink::Lz4(FrameEncoder::with_frame_info(info, files))
            }
            false => Sink::Plain(files),
        };
        Writer { sink, digest: Sha256::new(), size: 0 }
    }

    /// Write the rest to the storage, and give what the part's files keep.
    pub fn finish(self) -> Result<Stored> {
        let (files, compressed) = match self.sink {
            Sink::Plain(files) => (files, false),
            Sink::Lz4(encoder) => (encoder.finish().context("finish compressing")?, true),
        };
        let (files, stored) = files.finish().context("write the backup's files")?;
        Ok(Stored { files, size: self.size, stored, compressed, sha256: hex::encode(self.digest.finalize()) })
    }
}

impl Write for Writer<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = match &mut self.sink {
            Sink::Plain(files) => files.write(buf)?,
            Sink::Lz4(encoder) => encoder.write(buf)?,
        };
        self.digest.update(&buf[..n]);
        self.size += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.sink {
            Sink::Plain(files) => files.flush(),
            Sink::Lz4(encoder) => encoder.flush(),
        }
    }
}

/// A part's files read one after another, as one.
struct Joined<'a> {
    from: &'a dyn Shelved,
    names: Vec<String>,
    next: usize,
    open: Option<BufReader<Box<dyn Read + Send + 'a>>>,
}

impl Read for Joined<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if let Some(file) = &mut self.open {
                let n = file.read(buf)?;
                if n > 0 || buf.is_empty() {
                    return Ok(n);
                }
            }
            let Some(name) = self.names.get(self.next) else { return Ok(0) };
            self.open = Some(BufReader::with_capacity(1 << 20, self.from.open(name)?));
            self.next += 1;
        }
    }
}

/// A part read back from its files, what it holds counted and digested as
/// it goes.
pub struct Reader<'a> {
    source: Box<dyn Read + 'a>,
    digest: Sha256,
    size: u64,
}

impl<'a> Reader<'a> {
    /// The part `stored` among the backup's files in `from`.
    pub fn open(from: &'a dyn Shelved, stored: &Stored) -> Reader<'a> {
        let joined = Joined { from, names: stored.files.clone(), next: 0, open: None };
        let source: Box<dyn Read + 'a> = match stored.compressed {
            true => Box::new(FrameDecoder::new(joined)),
            false => Box::new(joined),
        };
        Reader { source, digest: Sha256::new(), size: 0 }
    }

    /// Once all of it is read: whether it is what was stored.
    pub fn check(self, stored: &Stored) -> Result<()> {
        ensure!(self.size == stored.size, "the backup holds {} bytes where {} were stored", self.size, stored.size);
        let digest = hex::encode(self.digest.finalize());
        ensure!(digest == stored.sha256, "the backup does not hold what was stored: its digest is {digest}, {} was stored", stored.sha256);
        Ok(())
    }
}

impl Read for Reader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.source.read(buf)?;
        self.digest.update(&buf[..n]);
        self.size += n as u64;
        Ok(n)
    }
}

/// The SHA-256 of the first `len` bytes `from` gives, in hex as a part's is
/// kept: a partition read back once a part is written to it, to see that
/// it holds the part. Tells how many bytes are read so far.
pub fn digest(mut from: impl Read, len: u64, progress: &mut dyn FnMut(u64)) -> io::Result<String> {
    let mut digest = Sha256::new();
    let mut buf = vec![0u8; 4 << 20];
    let mut done = 0u64;
    while done < len {
        let want = (len - done).min(buf.len() as u64) as usize;
        from.read_exact(&mut buf[..want])?;
        digest.update(&buf[..want]);
        done += want as u64;
        progress(done);
    }
    Ok(hex::encode(digest.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scratch(test: &str) -> PathBuf {
        let at = std::env::temp_dir().join(format!("skyward-store-{test}-{}", std::process::id()));
        if at.exists() {
            fs::remove_dir_all(&at).unwrap();
        }
        fs::create_dir_all(&at).unwrap();
        at
    }

    /// A folder whose files are cut at `limit` bytes.
    fn folder(at: &Path, limit: u64) -> Folder {
        Folder { limit, ..Folder::new(at, Ownership::Kept) }
    }

    /// Bytes that compress some way but not all the way.
    fn sample(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i % 251) as u8 ^ (i / 997) as u8).collect()
    }

    #[test]
    fn a_part_is_cut_into_files_and_read_back_whole() {
        let at = scratch("cut");
        for compress in [false, true] {
            let name = if compress { "packed" } else { "plain" };
            let held = sample(2_500);
            let mut shelf = folder(&at, 1_000);
            let mut w = Writer::create(&mut shelf, name, compress);
            w.write_all(&held).unwrap();
            let stored = w.finish().unwrap();
            assert_eq!((stored.size, stored.compressed), (2_500, compress));
            if !compress {
                assert_eq!(stored.files, ["plain.000", "plain.001", "plain.002"], "cut at the limit");
                assert_eq!(stored.stored, 2_500);
            }
            let mut r = Reader::open(&at, &stored);
            let mut back = Vec::new();
            r.read_to_end(&mut back).unwrap();
            assert_eq!(back, held);
            r.check(&stored).unwrap();
        }
        fs::remove_dir_all(&at).unwrap();
    }

    #[test]
    fn a_part_that_changed_after_it_was_stored_fails_its_check() {
        let at = scratch("changed");
        let mut shelf = folder(&at, 1_000);
        let mut w = Writer::create(&mut shelf, "boot", false);
        w.write_all(&sample(1_500)).unwrap();
        let stored = w.finish().unwrap();
        let second = at.join("boot.001");
        let mut bytes = fs::read(&second).unwrap();
        bytes[10] ^= 1;
        fs::write(&second, bytes).unwrap();
        let mut r = Reader::open(&at, &stored);
        io::copy(&mut r, &mut io::sink()).unwrap();
        assert!(r.check(&stored).is_err());
        fs::remove_file(&second).unwrap();
        let mut r = Reader::open(&at, &stored);
        assert!(io::copy(&mut r, &mut io::sink()).is_err(), "a file gone is an error");
        fs::remove_dir_all(&at).unwrap();
    }

    #[test]
    fn what_is_read_back_digests_as_the_part_was_stored() {
        let at = scratch("digest");
        let held = sample(3_000);
        let mut shelf = folder(&at, 1_000);
        let mut w = Writer::create(&mut shelf, "dtbo", true);
        w.write_all(&held).unwrap();
        let stored = w.finish().unwrap();
        // A partition is larger than what went into it; only the part's
        // bytes count.
        let mut partition = held.clone();
        partition.extend([0xff; 512]);
        let mut told = 0;
        assert_eq!(digest(partition.as_slice(), stored.size, &mut |n| told = n).unwrap(), stored.sha256);
        assert_eq!(told, 3_000);
        partition[2_999] ^= 1;
        assert_ne!(digest(partition.as_slice(), stored.size, &mut |_| {}).unwrap(), stored.sha256);
        assert!(digest(&held[..10], stored.size, &mut |_| {}).is_err(), "a partition too small to hold the part");
        fs::remove_dir_all(&at).unwrap();
    }

    #[test]
    fn an_empty_part_still_has_a_file() {
        let at = scratch("empty");
        let stored = Writer::create(&mut folder(&at, 1_000), "fsc", true).finish().unwrap();
        assert_eq!(stored.files, ["fsc.000"]);
        let mut r = Reader::open(&at, &stored);
        assert_eq!(io::copy(&mut r, &mut io::sink()).unwrap(), 0);
        r.check(&stored).unwrap();
        fs::remove_dir_all(&at).unwrap();
    }
}
