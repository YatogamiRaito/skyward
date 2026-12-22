//! The phone's key service of the older kind, Keymaster 4.0, which phones
//! that shipped before KeyMint serve, the Galaxy S20 FE among them
//! (Samsung's in its secure world, beside a second one in its secure
//! processor). It is spoken in the older layout ([`skyward_binder::hidl`]),
//! and a decryption it opens is a number, not an object.
//!
//! Every call, its place among the interface's methods and the layout of
//! each structure is as the phone's own proxy writes it
//! (`BpHwKeymasterDevice` and `writeEmbeddedToParcel` in the system's
//! `android.hardware.keymaster@4.0.so`, read on a Galaxy S20 FE).
//!
//! This holds nothing that changes a key. A key made under another build
//! of the phone's firmware than the one running is turned down by the
//! service, and is left turned down here: renewing it gives a key for this
//! build only, and one written back would leave the phone's own system,
//! started under its own build, with keys it can no longer use.

use crate::sharedsecret::Parameters;
use crate::token::Token;
use anyhow::{bail, ensure, Context, Result};
use skyward_binder::hidl::{Answer, Message, FRAME_BYTES};

/// The interface, and which of its services the phone's own system uses
/// for its storage keys: the one in the secure world, not the one in the
/// secure processor.
pub const INTERFACE: &str = "android.hardware.keymaster@4.0::IKeymasterDevice";
pub const INSTANCE: &str = "default";

/// The one in the secure processor.
pub const IN_PROCESSOR: &str = "strongbox";

/// A parameter: its tag, then its value as a number, then its bytes, as a
/// frame sixteen bytes in.
const PARAMETER_BYTES: usize = 0x20;
const PARAMETER_VALUE: usize = 0x08;
const PARAMETER_BLOB: usize = 0x10;

/// The note the secure world writes when a screen lock is answered: what
/// it was asked for, the user, the enrolment, the kind of answer, when,
/// and its signature as a frame forty bytes in.
const NOTE_BYTES: usize = 0x38;
const NOTE_MAC: usize = 0x28;

/// What a key service of the secure processor's kind would vouch for a
/// key of the secure world's: its parameters as a frame sixteen bytes in,
/// its signature as one forty bytes in. Nothing here asks for one.
const VOUCHED_BYTES: usize = 0x38;
const VOUCHED_PARAMETERS: usize = 0x10;
const VOUCHED_MAC: usize = 0x28;

/// What a key may be used for, which the service tells in two lists: what
/// it holds to itself and what it leaves to the system.
const CHARACTERISTICS_BYTES: usize = 0x20;

/// What the service answers when it did what it was asked.
const OK: i32 = 0;

/// What it answers for a key made under an older build of the firmware.
pub const KEY_REQUIRES_UPGRADE: i32 = -62;

/// Its answers that say something to whoever reads the log, by number.
const ERRORS: [(i32, &str); 9] = [
    (-4, "it does not take the purpose asked"),
    (-26, "the key is guarded by a screen lock that was not answered"),
    (-28, "the key was not found"),
    (-30, "the decryption did not check out: the key or what it is bound to is not the one it was made with"),
    (-33, "it cannot open the key: the key was made under a newer build of the phone's firmware, or by another phone, or is bound to something not given back"),
    (-38, "the decryption it names is not open"),
    (KEY_REQUIRES_UPGRADE, "the key was made under an older build of the phone's firmware than the one running"),
    (-64, "the key is guarded by a time that has passed"),
    (-1000, "something went wrong inside it"),
];

/// Keystore's own mark on a key blob it keeps for a key service of the
/// older kind, and the one byte that follows it: which service made the
/// key. The mark's name ends in no zero of its own; the zero after it on a
/// key of the hardware's is that byte.
const COMPAT_MARK: &[u8; 7] = b"pKMblob";
const COMPAT_HARDWARE: u8 = 0;

/// The tag of the root of trust the secure world binds keys to, which
/// Samsung's service hands back with a decryption it opens: the bytes kind
/// and the number 704.
pub const ROOT_OF_TRUST: i32 = 0x9000_02c0_u32 as i32;

/// The most parameters one list is read with. The service hands back a
/// handful; more says the reply is not what it should be.
const MOST_PARAMETERS: usize = 256;

/// The key blob as the service took it from keystore, where keystore kept
/// it under its own mark: Android's own system reaches a key service of
/// this kind through keystore, which marks each blob with which service
/// made it and takes the mark off before handing the blob over. A blob of
/// the software service keystore keeps beside it is not one any service
/// here can open.
pub fn unmarked(blob: &[u8]) -> Result<&[u8]> {
    let Some(rest) = blob.strip_prefix(COMPAT_MARK) else { return Ok(blob) };
    match rest.split_first() {
        Some((&COMPAT_HARDWARE, key)) => Ok(key),
        Some((made_by, _)) => bail!("the key was made by keystore's own software service ({made_by}), which runs only in Android"),
        None => bail!("the key blob ends at keystore's mark"),
    }
}

/// A parameter's value, as the service is given one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Value<'a> {
    /// A number of any width, or an enumeration's.
    Number(u64),
    Bytes(&'a [u8]),
}

/// A parameter the service handed back: its tag, its value as a number,
/// and its bytes, of which only one says anything for any one tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Given {
    pub tag: i32,
    pub number: u64,
    pub bytes: Vec<u8>,
}

/// Write a list of parameters: the frame, the parameters, and each one's
/// bytes, in that order.
pub fn write_parameters(call: &mut Message, parameters: &[(i32, Value)]) {
    let frame = call.structure(Message::frame(parameters.len()).to_vec());
    let mut items = vec![0u8; parameters.len() * PARAMETER_BYTES];
    for (i, (tag, value)) in parameters.iter().enumerate() {
        let at = i * PARAMETER_BYTES;
        items[at..at + 4].copy_from_slice(&(*tag as u32).to_le_bytes());
        match value {
            Value::Number(n) => items[at + PARAMETER_VALUE..at + PARAMETER_VALUE + 8].copy_from_slice(&n.to_le_bytes()),
            Value::Bytes(b) => items[at + PARAMETER_BLOB..at + PARAMETER_BLOB + FRAME_BYTES].copy_from_slice(&Message::frame(b.len())),
        }
    }
    let items_at = call.inside(items, frame, 0);
    for (i, (_, value)) in parameters.iter().enumerate() {
        let bytes = match value {
            Value::Bytes(b) => b.to_vec(),
            Value::Number(_) => Vec::new(),
        };
        call.inside(bytes, items_at, (i * PARAMETER_BYTES + PARAMETER_BLOB) as u64);
    }
}

/// Write the note of an answered screen lock, or an empty one where
/// nothing was answered, which a key no screen lock guards takes.
pub fn write_note(call: &mut Message, note: Option<&Token>) {
    let mut raw = vec![0u8; NOTE_BYTES];
    let mac = note.map(|n| n.mac.clone()).unwrap_or_default();
    if let Some(n) = note {
        raw[0x00..0x08].copy_from_slice(&n.challenge.to_le_bytes());
        raw[0x08..0x10].copy_from_slice(&n.user.to_le_bytes());
        raw[0x10..0x18].copy_from_slice(&n.authenticator.to_le_bytes());
        raw[0x18..0x1c].copy_from_slice(&(n.kind as u32).to_le_bytes());
        raw[0x20..0x28].copy_from_slice(&n.when.to_le_bytes());
    }
    raw[NOTE_MAC..NOTE_MAC + FRAME_BYTES].copy_from_slice(&Message::frame(mac.len()));
    let at = call.structure(raw);
    call.inside(mac, at, NOTE_MAC as u64);
}

/// Write the empty word of a secure processor's key service, which a
/// decryption by the secure world's own takes.
pub fn write_nothing_vouched(call: &mut Message) {
    let at = call.structure(vec![0u8; VOUCHED_BYTES]);
    call.inside(Vec::new(), at, VOUCHED_PARAMETERS as u64);
    call.inside(Vec::new(), at, VOUCHED_MAC as u64);
}

/// What one key service brings to the agreement on the key notes are
/// signed with: the frame of its seed, then its number used once.
const SHARED_BYTES: usize = 0x30;
const SHARED_NONCE: std::ops::Range<usize> = 0x10..0x30;

/// Write what every key service brought to the agreement: the frame, what
/// each brought, and each one's seed, in that order.
pub fn write_shared(call: &mut Message, all: &[Parameters]) -> Result<()> {
    let frame = call.structure(Message::frame(all.len()).to_vec());
    let mut items = vec![0u8; all.len() * SHARED_BYTES];
    for (item, p) in items.as_chunks_mut::<SHARED_BYTES>().0.iter_mut().zip(all) {
        ensure!(p.nonce.len() == SHARED_NONCE.len(), "a number used once of {} bytes", p.nonce.len());
        item[..FRAME_BYTES].copy_from_slice(&Message::frame(p.seed.len()));
        item[SHARED_NONCE].copy_from_slice(&p.nonce);
    }
    let items_at = call.inside(items, frame, 0);
    for (i, p) in all.iter().enumerate() {
        call.inside(p.seed.clone(), items_at, (i * SHARED_BYTES) as u64);
    }
    Ok(())
}

/// Read what a key service brings to the agreement.
pub fn read_shared(read: &mut Answer) -> Result<Parameters> {
    let raw = read.buffer().context("read what the key service brings")?;
    ensure!(raw.len() == SHARED_BYTES, "what the key service brings came in {} bytes", raw.len());
    let count = u32::from_le_bytes(raw[8..12].try_into().expect("four bytes")) as usize;
    let seed = read.buffer().context("read the seed the key service keeps")?;
    ensure!(seed.len() == count, "a seed of {} bytes where its frame counts {count}", seed.len());
    Ok(Parameters { seed: seed.to_vec(), nonce: raw[SHARED_NONCE].to_vec() })
}

/// How many items a frame the service handed back counts.
fn counted(frame: &[u8]) -> Result<usize> {
    ensure!(frame.len() == FRAME_BYTES, "a frame of {} bytes", frame.len());
    let count = u32::from_le_bytes(frame[8..12].try_into().expect("four bytes")) as usize;
    ensure!(count <= MOST_PARAMETERS, "a list of {count} items, more than a key service hands back");
    Ok(count)
}

/// Read `count` parameters as they follow a frame: the parameters, then
/// each one's bytes.
fn read_items(read: &mut Answer, count: usize) -> Result<Vec<Given>> {
    let items = read.buffer().context("read the parameters")?;
    ensure!(items.len() == count * PARAMETER_BYTES, "{count} parameters in {} bytes", items.len());
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let at = i * PARAMETER_BYTES;
        let tag = u32::from_le_bytes(items[at..at + 4].try_into().expect("four bytes")) as i32;
        let number = u64::from_le_bytes(items[at + PARAMETER_VALUE..at + PARAMETER_VALUE + 8].try_into().expect("eight bytes"));
        let bytes = read.buffer().with_context(|| format!("read the bytes of parameter {tag:#x}"))?.to_vec();
        out.push(Given { tag, number, bytes });
    }
    Ok(out)
}

/// Read a list of parameters handed back as a value of its own.
pub fn read_parameters(read: &mut Answer) -> Result<Vec<Given>> {
    let count = counted(read.buffer().context("read the frame of the parameters")?)?;
    read_items(read, count)
}

/// Read what a key may be used for: what the service leaves to the system,
/// then what it holds to itself.
pub fn read_characteristics(read: &mut Answer) -> Result<Vec<Given>> {
    let both = read.buffer().context("read what the key may be used for")?;
    ensure!(both.len() == CHARACTERISTICS_BYTES, "what the key may be used for came in {} bytes", both.len());
    let software = counted(&both[..FRAME_BYTES])?;
    let hardware = counted(&both[FRAME_BYTES..])?;
    let mut out = read_items(read, software)?;
    out.extend(read_items(read, hardware)?);
    Ok(out)
}

/// Read a run of bytes handed back as a value of its own.
pub fn read_bytes(read: &mut Answer) -> Result<Vec<u8>> {
    let count = {
        let frame = read.buffer().context("read the frame of the bytes")?;
        ensure!(frame.len() == FRAME_BYTES, "a frame of {} bytes", frame.len());
        u32::from_le_bytes(frame[8..12].try_into().expect("four bytes")) as usize
    };
    let bytes = read.buffer().context("read the bytes")?;
    ensure!(bytes.len() == count, "{} bytes where the frame counts {count}", bytes.len());
    Ok(bytes.to_vec())
}

/// Turn the service's answer into an error where it is not that it did
/// what it was asked.
pub fn answered(code: i32, asked: &str) -> Result<()> {
    if code == OK {
        return Ok(());
    }
    let said = ERRORS.iter().find(|(c, _)| *c == code).map_or("", |(_, said)| said);
    Err(Refusal { code }).with_context(|| match said.is_empty() {
        true => format!("{asked}: the key service answered {code}"),
        false => format!("{asked}: the key service answered {code}, {said}"),
    })
}

/// The service's answer where it did not do what it was asked, kept so
/// the one that a key needs renewing can be told apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refusal {
    pub code: i32,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the key service answered {}", self.code)
    }
}

impl std::error::Error for Refusal {}

/// The service's answer in `e`, where `e` is one.
pub fn refused_with(e: &anyhow::Error) -> Option<i32> {
    e.downcast_ref::<Refusal>().map(|r| r.code)
}

/// What the service says of itself.
pub struct Described {
    pub security_level: u32,
    pub name: String,
    pub author: String,
}

/// The parameters a decryption with an AES-GCM key is opened with, as
/// Android's vold opens one through keystore: the block mode, the padding,
/// the tag's length, what the key is bound to where it is bound to
/// anything, the nonce, and the purpose, which keystore leaves among them.
pub fn gcm_parameters<'a>(app_id: &'a [u8], nonce: &'a [u8]) -> Vec<(i32, Value<'a>)> {
    const TAG_PURPOSE: i32 = 0x2000_0001;
    const TAG_BLOCK_MODE: i32 = 0x2000_0004;
    const TAG_PADDING: i32 = 0x2000_0006;
    const TAG_MAC_LENGTH: i32 = 0x3000_03eb;
    const TAG_APPLICATION_ID: i32 = 0x9000_0259_u32 as i32;
    const TAG_NONCE: i32 = 0x9000_03e9_u32 as i32;
    const BLOCK_MODE_GCM: u64 = 32;
    const PADDING_NONE: u64 = 1;
    const PURPOSE_DECRYPT: u64 = 1;
    let mut out = vec![
        (TAG_BLOCK_MODE, Value::Number(BLOCK_MODE_GCM)),
        (TAG_PADDING, Value::Number(PADDING_NONE)),
        (TAG_MAC_LENGTH, Value::Number(128)),
    ];
    // What the key is bound to is named only where there is something, as
    // for the newer service: naming an empty binding is not the same to
    // the secure world as naming none.
    if !app_id.is_empty() {
        out.push((TAG_APPLICATION_ID, Value::Bytes(app_id)));
    }
    out.push((TAG_NONCE, Value::Bytes(nonce)));
    out.push((TAG_PURPOSE, Value::Number(PURPOSE_DECRYPT)));
    out
}

#[cfg(target_os = "android")]
pub use device::{agree, Keymaster4};

#[cfg(target_os = "android")]
mod device {
    use super::*;
    use skyward_binder::driver::{Binder, Handle};
    use skyward_binder::hidl;

    /// The calls, by their place among the interface's methods.
    const GET_HARDWARE_INFO: u32 = 1;
    const GET_HMAC_SHARING_PARAMETERS: u32 = 2;
    const COMPUTE_SHARED_HMAC: u32 = 3;
    const GET_KEY_CHARACTERISTICS: u32 = 9;
    const BEGIN: u32 = 16;
    const UPDATE: u32 = 17;
    const FINISH: u32 = 18;
    const ABORT: u32 = 19;

    /// The purpose a decryption is opened for, given beside the parameters.
    const PURPOSE_DECRYPT: u32 = 1;

    /// Read text handed back as a value of its own, which carries a
    /// terminator its count leaves out.
    fn read_text(read: &mut Answer) -> Result<String> {
        let frame = read.buffer().context("read the frame of the text")?;
        ensure!(frame.len() == FRAME_BYTES, "a frame of {} bytes", frame.len());
        let count = u32::from_le_bytes(frame[8..12].try_into().expect("four bytes")) as usize;
        let raw = read.buffer().context("read the text")?;
        ensure!(raw.len() >= count, "{} bytes of text where the frame counts {count}", raw.len());
        Ok(String::from_utf8_lossy(&raw[..count]).into_owned())
    }


    /// The running service, as this program talks to it.
    pub struct Keymaster4<'a> {
        device: Handle<'a>,
    }

    /// A decryption the service opened: its number, and the parameters it
    /// handed back with it.
    pub struct Opened {
        pub handle: u64,
        pub given: Vec<Given>,
    }

    /// Have the key service of the secure world and the one of the secure
    /// processor agree on the key notes are signed with, as Android's own
    /// key service has them agree as the phone starts, in the order it
    /// gives what they brought: sorted. Until they have, a note written in
    /// the secure processor is none to the secure world.
    pub fn agree(hardware: &Binder) -> Result<()> {
        let mut parts = Vec::new();
        for instance in [INSTANCE, IN_PROCESSOR] {
            let device = hidl::find(hardware, INTERFACE, instance)?.with_context(|| format!("{INTERFACE}/{instance} is not running"))?;
            parts.push((instance, Keymaster4 { device }));
        }
        let mut all = parts.iter().map(|(name, part)| part.shared().with_context(|| name.to_string())).collect::<Result<Vec<_>>>()?;
        all.sort();
        let said = parts.iter().map(|(name, part)| part.compute(&all).with_context(|| name.to_string())).collect::<Result<Vec<_>>>()?;
        ensure!(said.windows(2).all(|two| two[0] == two[1]), "the secure processor worked out another key than the secure world");
        Ok(())
    }

    impl<'a> Keymaster4<'a> {
        /// The service, where it has registered with the directory of
        /// hardware services.
        pub fn open(hardware: &'a Binder) -> Result<Option<Keymaster4<'a>>> {
            Ok(hidl::find(hardware, INTERFACE, INSTANCE)?.map(|device| Keymaster4 { device }))
        }

        /// What the service brings to the agreement on the key notes are
        /// signed with.
        fn shared(&self) -> Result<Parameters> {
            const ASKED: &str = "ask what the key service brings to the agreement";
            let reply = self.device.transact(GET_HMAC_SHARING_PARAMETERS, &Message::call(INTERFACE)).context(ASKED)?;
            let mut read = Answer::new(reply.bytes());
            read.status().context(ASKED)?;
            answered(read.i32()?, ASKED)?;
            read_shared(&mut read)
        }

        /// Have the service work out the key from what `all` brought, and
        /// give what tells whether it is the one the others worked out.
        fn compute(&self, all: &[Parameters]) -> Result<Vec<u8>> {
            const ASKED: &str = "have the key service work out the key notes are signed with";
            let mut call = Message::call(INTERFACE);
            write_shared(&mut call, all)?;
            let reply = self.device.transact(COMPUTE_SHARED_HMAC, &call).context(ASKED)?;
            let mut read = Answer::new(reply.bytes());
            read.status().context(ASKED)?;
            answered(read.i32()?, ASKED)?;
            read_bytes(&mut read)
        }

        pub fn describe(&self) -> Result<Described> {
            let reply = self.device.transact(GET_HARDWARE_INFO, &Message::call(INTERFACE)).context("ask the key service about itself")?;
            let mut read = Answer::new(reply.bytes());
            read.status().context("ask the key service about itself")?;
            Ok(Described { security_level: read.u32()?, name: read_text(&mut read)?, author: read_text(&mut read)? })
        }

        /// What the key service says a key may be used for.
        pub fn characteristics(&self, key_blob: &[u8], app_id: &[u8]) -> Result<Vec<Given>> {
            let mut call = Message::call(INTERFACE);
            call.bytes(key_blob);
            call.bytes(app_id);
            call.bytes(&[]);
            let reply = self.device.transact(GET_KEY_CHARACTERISTICS, &call).context("ask what the key may be used for")?;
            let mut read = Answer::new(reply.bytes());
            read.status().context("ask what the key may be used for")?;
            answered(read.i32()?, "ask what the key may be used for")?;
            read_characteristics(&mut read)
        }

        /// Open a decryption with `key_blob`.
        pub fn begin(&self, key_blob: &[u8], parameters: &[(i32, Value)], note: Option<&Token>) -> Result<Opened> {
            let mut call = Message::call(INTERFACE);
            call.u32(PURPOSE_DECRYPT);
            call.bytes(key_blob);
            write_parameters(&mut call, parameters);
            write_note(&mut call, note);
            let reply = self.device.transact(BEGIN, &call).context("start a decryption")?;
            let mut read = Answer::new(reply.bytes());
            read.status().context("start a decryption")?;
            answered(read.i32()?, "start a decryption")?;
            let given = read_parameters(&mut read)?;
            let handle = read.u64().context("read the number of the decryption")?;
            Ok(Opened { handle, given })
        }

        /// Feed `input` to an open decryption, all of it, and give what it
        /// gave back. The service may take less than it is given at a time.
        pub fn update(&self, handle: u64, input: &[u8]) -> Result<Vec<u8>> {
            let mut out = Vec::new();
            let mut left = input;
            while !left.is_empty() {
                let mut call = Message::call(INTERFACE);
                call.u64(handle);
                write_parameters(&mut call, &[]);
                call.bytes(left);
                write_note(&mut call, None);
                write_nothing_vouched(&mut call);
                let reply = self.device.transact(UPDATE, &call).context("feed the decryption")?;
                let mut read = Answer::new(reply.bytes());
                read.status().context("feed the decryption")?;
                answered(read.i32()?, "feed the decryption")?;
                let took = read.u32().context("read how much the decryption took")? as usize;
                read_parameters(&mut read)?;
                out.extend_from_slice(&read_bytes(&mut read)?);
                ensure!(took > 0 && took <= left.len(), "the decryption took {took} of {} bytes", left.len());
                left = &left[took..];
            }
            Ok(out)
        }

        /// Close an open decryption, which is where a wrong key or a wrong
        /// binding is turned down, and give what it ended with.
        pub fn finish(&self, handle: u64) -> Result<Vec<u8>> {
            let mut call = Message::call(INTERFACE);
            call.u64(handle);
            write_parameters(&mut call, &[]);
            call.bytes(&[]);
            call.bytes(&[]);
            write_note(&mut call, None);
            write_nothing_vouched(&mut call);
            let reply = self.device.transact(FINISH, &call).context("close the decryption")?;
            let mut read = Answer::new(reply.bytes());
            read.status().context("close the decryption")?;
            answered(read.i32()?, "close the decryption")?;
            read_parameters(&mut read)?;
            read_bytes(&mut read)
        }

        /// Drop an open decryption without reading anything from it.
        pub fn abort(&self, handle: u64) -> Result<()> {
            let mut call = Message::call(INTERFACE);
            call.u64(handle);
            let reply = self.device.transact(ABORT, &call).context("drop the decryption")?;
            let mut read = Answer::new(reply.bytes());
            read.status().context("drop the decryption")?;
            answered(read.i32()?, "drop the decryption")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reply's address, pointing at `bytes`, the way the driver leaves
    /// one in this program's room.
    fn address(out: &mut Vec<u8>, bytes: &[u8]) {
        out.extend_from_slice(&u32::from_be_bytes([b'p', b't', b'*', 0x85]).to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        let at = if bytes.is_empty() { 0 } else { bytes.as_ptr() as u64 };
        out.extend_from_slice(&at.to_le_bytes());
        out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        out.extend_from_slice(&[0; 16]);
    }

    fn item(tag: i32, number: u64, blob_len: usize) -> Vec<u8> {
        let mut raw = vec![0u8; PARAMETER_BYTES];
        raw[0..4].copy_from_slice(&(tag as u32).to_le_bytes());
        raw[8..16].copy_from_slice(&number.to_le_bytes());
        raw[0x18..0x1c].copy_from_slice(&(blob_len as u32).to_le_bytes());
        raw
    }

    #[test]
    fn keystores_mark_is_taken_off_a_hardware_key_and_a_software_key_is_turned_down() {
        // The first bytes of the Galaxy S20 FE's metadata key, read off the
        // phone: the mark, one byte for the hardware, then the key.
        let measured = [0x70, 0x4b, 0x4d, 0x62, 0x6c, 0x6f, 0x62, 0x00, 0x30, 0x82, 0x01, 0xf6];
        assert_eq!(unmarked(&measured).unwrap(), [0x30, 0x82, 0x01, 0xf6]);
        assert_eq!(unmarked(b"\x30\x82\x01").unwrap(), b"\x30\x82\x01", "a blob with no mark is the service's own");
        assert!(unmarked(b"pKMblob\x01rest").is_err(), "keystore's software service runs only in Android");
        assert!(unmarked(b"pKMblob").is_err());
    }

    #[test]
    fn parameters_are_written_as_the_phones_proxy_writes_them() {
        let mut call = Message::call(INTERFACE);
        write_parameters(&mut call, &gcm_parameters(&[1; 64], &[2; 12]));
        // The frame, the six parameters, and a part for each one's bytes.
        let (values, addresses) = (skyward_binder::parcel::Payload::values(&call), skyward_binder::parcel::Payload::addresses(&call));
        assert_eq!(addresses.len(), 2 + 6);
        let field = |i: usize, at: usize| u64::from_le_bytes(values[addresses[i] as usize + at..addresses[i] as usize + at + 8].try_into().unwrap());
        assert_eq!(field(1, 16), 32 * 6, "six parameters of thirty-two bytes");
        // Each parameter's bytes are pointed at from sixteen bytes into it.
        assert_eq!((2..8).map(|i| field(i, 32)).collect::<Vec<_>>(), vec![16, 48, 80, 112, 144, 176]);
        assert_eq!((2..8).map(|i| field(i, 24)).collect::<Vec<_>>(), vec![1; 6], "inside the parameters");
        assert_eq!((2..8).map(|i| field(i, 16)).collect::<Vec<_>>(), vec![0, 0, 0, 64, 12, 0], "only the binding and the nonce carry bytes");
    }

    #[test]
    fn the_binding_is_left_out_where_there_is_none() {
        let with = gcm_parameters(&[1], &[0; 12]);
        let without = gcm_parameters(&[], &[0; 12]);
        assert_eq!(with.len(), without.len() + 1);
        assert!(!without.iter().any(|(tag, _)| *tag == 0x9000_0259_u32 as i32));
    }

    #[test]
    fn an_empty_note_still_has_its_signature_part_forty_bytes_in() {
        let mut call = Message::call(INTERFACE);
        write_note(&mut call, None);
        let (values, addresses) = (skyward_binder::parcel::Payload::values(&call), skyward_binder::parcel::Payload::addresses(&call));
        assert_eq!(addresses.len(), 2);
        let field = |i: usize, at: usize| u64::from_le_bytes(values[addresses[i] as usize + at..addresses[i] as usize + at + 8].try_into().unwrap());
        assert_eq!(field(0, 16), NOTE_BYTES as u64);
        assert_eq!(field(1, 32), NOTE_MAC as u64);
    }

    #[test]
    fn a_note_carries_the_answer_in_its_fields() {
        let note = Token { challenge: 1, user: 2, authenticator: 3, kind: 1, when: 5, mac: vec![9; 32] };
        let mut call = Message::call(INTERFACE);
        write_note(&mut call, Some(&note));
        let (values, addresses) = (skyward_binder::parcel::Payload::values(&call), skyward_binder::parcel::Payload::addresses(&call));
        let pointed = |i: usize| {
            let at = addresses[i] as usize;
            let p = u64::from_le_bytes(values[at + 8..at + 16].try_into().unwrap());
            let n = u64::from_le_bytes(values[at + 16..at + 24].try_into().unwrap()) as usize;
            unsafe { std::slice::from_raw_parts(p as *const u8, n) }.to_vec()
        };
        let raw = pointed(0);
        assert_eq!(i64::from_le_bytes(raw[8..16].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(raw[0x18..0x1c].try_into().unwrap()), 1);
        assert_eq!(i64::from_le_bytes(raw[0x20..0x28].try_into().unwrap()), 5);
        assert_eq!(u32::from_le_bytes(raw[0x30..0x34].try_into().unwrap()), 32, "the frame counts the signature");
        assert_eq!(pointed(1), vec![9; 32]);
    }

    #[test]
    fn parameters_handed_back_are_read_with_their_bytes() {
        let rot = [7u8; 16];
        let mut items = item(ROOT_OF_TRUST, 0, rot.len());
        items.extend_from_slice(&item(0x3000_03eb, 128, 0));
        let frame = Message::frame(2);
        let mut reply = Vec::new();
        address(&mut reply, &frame);
        address(&mut reply, &items);
        address(&mut reply, &rot);
        address(&mut reply, &[]);
        let given = read_parameters(&mut Answer::new(&reply)).unwrap();
        assert_eq!(given.len(), 2);
        assert_eq!(given[0], Given { tag: ROOT_OF_TRUST, number: 0, bytes: rot.to_vec() });
        assert_eq!(given[1].number, 128);
        assert!(given[1].bytes.is_empty());
    }

    #[test]
    fn what_a_key_may_be_used_for_is_read_from_both_lists() {
        let mut both = Message::frame(1).to_vec();
        both.extend_from_slice(&Message::frame(1));
        let (software, hardware) = (item(0x1000_02bd, 1, 0), item(0x3000_02c2, 160000, 0));
        let mut reply = Vec::new();
        address(&mut reply, &both);
        address(&mut reply, &software);
        address(&mut reply, &[]);
        address(&mut reply, &hardware);
        address(&mut reply, &[]);
        let given = read_characteristics(&mut Answer::new(&reply)).unwrap();
        assert_eq!(given.iter().map(|g| g.number).collect::<Vec<_>>(), vec![1, 160000]);
    }

    #[test]
    fn what_the_key_services_bring_is_written_and_read_as_the_phones_proxy_does() {
        let all = [Parameters { seed: Vec::new(), nonce: vec![1; 32] }, Parameters { seed: vec![7; 32], nonce: vec![2; 32] }];
        let mut call = Message::call(INTERFACE);
        write_shared(&mut call, &all).unwrap();
        let (values, addresses) = (skyward_binder::parcel::Payload::values(&call), skyward_binder::parcel::Payload::addresses(&call));
        let field = |i: usize, at: usize| u64::from_le_bytes(values[addresses[i] as usize + at..addresses[i] as usize + at + 8].try_into().unwrap());
        assert_eq!((0..4).map(|i| field(i, 16)).collect::<Vec<_>>(), [16, 0x60, 0, 32], "the frame, both, and each one's seed");
        assert_eq!((1..4).map(|i| (field(i, 24), field(i, 32))).collect::<Vec<_>>(), [(0, 0), (1, 0), (1, 0x30)], "each inside what points at it");
        let items = unsafe { std::slice::from_raw_parts(field(1, 8) as *const u8, 0x60) };
        assert_eq!((items[8], &items[0x10..0x30], items[0x38], &items[0x40..0x60]), (0, &[1u8; 32][..], 32, &[2u8; 32][..]));

        let mut reply = Vec::new();
        address(&mut reply, &items[0x30..]);
        address(&mut reply, &all[1].seed);
        assert_eq!(read_shared(&mut Answer::new(&reply)).unwrap(), all[1]);
        let mut short = Vec::new();
        address(&mut short, &items[0x30..]);
        address(&mut short, &[7; 31]);
        assert!(read_shared(&mut Answer::new(&short)).is_err(), "fewer bytes than the frame counts");
        assert!(write_shared(&mut Message::call(INTERFACE), &[Parameters::default()]).is_err(), "no number used once");
    }

    #[test]
    fn a_list_counted_wrong_is_an_error() {
        let frame = Message::frame(2);
        let items = item(1, 0, 0);
        let mut reply = Vec::new();
        address(&mut reply, &frame);
        address(&mut reply, &items);
        assert!(read_parameters(&mut Answer::new(&reply)).is_err(), "two counted, one there");
        let mut huge = Message::frame(0);
        huge[8..12].copy_from_slice(&100_000u32.to_le_bytes());
        let mut reply = Vec::new();
        address(&mut reply, &huge);
        assert!(read_parameters(&mut Answer::new(&reply)).is_err());
    }

    #[test]
    fn bytes_handed_back_must_be_as_many_as_their_frame_counts() {
        let data = [1u8, 2, 3];
        let mut reply = Vec::new();
        address(&mut reply, &Message::frame(3));
        address(&mut reply, &data);
        assert_eq!(read_bytes(&mut Answer::new(&reply)).unwrap(), vec![1, 2, 3]);
        let mut wrong = Vec::new();
        address(&mut wrong, &Message::frame(4));
        address(&mut wrong, &data);
        assert!(read_bytes(&mut Answer::new(&wrong)).is_err());
    }

    #[test]
    fn a_key_made_under_an_older_build_is_told_apart() {
        let e = answered(KEY_REQUIRES_UPGRADE, "start a decryption").unwrap_err();
        assert_eq!(refused_with(&e), Some(KEY_REQUIRES_UPGRADE));
        assert!(format!("{e:#}").contains("older build"));
        assert!(answered(OK, "start").is_ok());
        assert_eq!(refused_with(&answered(-30, "x").unwrap_err()), Some(-30));
    }
}
