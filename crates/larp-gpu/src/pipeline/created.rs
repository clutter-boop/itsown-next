//! Every pipeline the title creates, kept on disk as the title described
//! it with the containers of its shaders, so that the next start can make
//! the host pipeline of each before the title creates it (`make::listed`).
//!
//! The title creates its whole set while it loads, the same in every run:
//! some 60,000 in its first seconds, before its menu (54,474 vertex and
//! pixel pipelines, its 2,682 compute, 2,829 with a mesh stage), and some
//! 23,500 after the start is pressed, about 23 s before its world's first
//! frame (21,984 of them with a mesh stage: the world's materials); tens
//! more in minutes of play. It never says which of
//! them a place in the world draws with: its own are precompiled, so it
//! creates every permutation and binds what it needs. Compiled anew the
//! second batch takes minutes (3.5 of them on 32 threads) and
//! the title gives it 23 seconds; with this list they are compiled while
//! the menu shows.
//!
//! A record is one creation: its shaders by stage and container hash, then
//! the subobjects of its stream that the graphics state reads
//! (`GraphicsState::read`), as the title passed them, with an input
//! layout's elements and names written out in place of its pointers. A
//! record replayed goes through the same reading as the title's call, so
//! the list outlives a change to how those subobjects are read, and a
//! change to the translator. A subobject type the reading newly takes is
//! not in the records written before: the runs after such a change list
//! those creations again, and the files are then to be deleted for a run
//! to write anew.
//!
//! Three files beside the pipelines' blobs. [`FILE`]: [`TAG`], then each record
//! behind its length. [`SHADERS_FILE`]: the containers the records name.
//! [`QUADS_FILE`]: the keys of the pipelines a draw asked a quad mask
//! variant of, which the title says only at the draw ([`note_quad`]). A
//! run appends what the files lack; creations are told apart by the key a
//! title pipeline has across runs (`make::key_of`: the title's bytes can
//! differ in their padding). The creating thread only puts its record
//! aside ([`note`]); the files are read and written by whoever saves
//! ([`save`]: the blobs' writer, and the end). A run's first save reads the files whole
//! and works out every record's key, on the saving thread. A file's
//! reading ends at the first record that does not read (one a kill cut
//! short), and the next append writes over it.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::PCSTR;

use super::Shader;
use super::host::GraphicsState;

const FILE: &str = "created-pipelines.bin";
const TAG: &[u8; 8] = b"VICPSOS1";
/// The containers of the listed creations' shaders, each behind its length.
const SHADERS_FILE: &str = "created-shaders.bin";
const SHADERS_TAG: &[u8; 8] = b"VICPSHD1";
/// The keys of the pipelines a draw asked a quad mask variant of, a line each.
const QUADS_FILE: &str = "quad-pipelines.txt";

/// The stages a record names, by their number in it.
const STAGES: [&str; 8] = ["vertex", "pixel", "domain", "hull", "geometry", "compute", "amplification", "mesh"];

/// The input layout's subobject type: the one whose data is pointers.
const INPUT_LAYOUT: u32 = 12;

/// One creation, taken down while the title's description is read.
pub(crate) struct Record {
    /// Per shader: its stage's number, then its container hash.
    shaders: Vec<u8>,
    count: u8,
    /// The subobjects of a stream, each as its type, its length and its
    /// data; `None` for a description that is no stream.
    state: Option<Vec<u8>>,
}

impl Record {
    pub(crate) fn new(stream: bool) -> Record {
        Record { shaders: Vec::new(), count: 0, state: stream.then(Vec::new) }
    }

    pub(crate) fn shader(&mut self, s: &Shader) {
        let (Some(stage), Ok(hash)) = (STAGES.iter().position(|&n| n == s.stage), u64::from_str_radix(&s.hash, 16))
        else {
            return;
        };
        self.shaders.push(stage as u8);
        self.shaders.extend_from_slice(&hash.to_le_bytes());
        self.count += 1;
    }

    /// Takes down a subobject the graphics state read.
    ///
    /// # Safety
    /// `at` points at a whole subobject of type `kind`, `size` bytes long.
    pub(crate) unsafe fn subobject(&mut self, kind: u32, at: *const u8, size: usize) {
        let Some(state) = &mut self.state else { return };
        let mut data = Vec::new();
        if kind == INPUT_LAYOUT {
            // SAFETY: an input layout's description lies at +8; its
            // elements and their names are the title's, alive for the call.
            unsafe {
                let layout = at.add(8).cast::<D3D12_INPUT_LAYOUT_DESC>().read_unaligned();
                if layout.pInputElementDescs.is_null() {
                    return;
                }
                let elements = std::slice::from_raw_parts(layout.pInputElementDescs, layout.NumElements as usize);
                data.extend_from_slice(&layout.NumElements.to_le_bytes());
                for e in elements {
                    let name = CStr::from_ptr(e.SemanticName.0.cast()).to_bytes();
                    data.extend_from_slice(&(name.len() as u32).to_le_bytes());
                    data.extend_from_slice(name);
                    for field in [
                        e.SemanticIndex,
                        e.Format.0 as u32,
                        e.InputSlot,
                        e.AlignedByteOffset,
                        e.InputSlotClass.0 as u32,
                        e.InstanceDataStepRate,
                    ] {
                        data.extend_from_slice(&field.to_le_bytes());
                    }
                }
            }
        } else {
            // SAFETY: the caller's subobject; its data begins at +4.
            data.extend_from_slice(unsafe { std::slice::from_raw_parts(at.add(4), size.saturating_sub(4)) });
        }
        state.extend_from_slice(&kind.to_le_bytes());
        state.extend_from_slice(&(data.len() as u32).to_le_bytes());
        state.extend_from_slice(&data);
    }

    fn body(&self) -> Vec<u8> {
        let mut body = vec![self.count];
        body.extend_from_slice(&self.shaders);
        body.push(u8::from(self.state.is_some()));
        body.extend_from_slice(self.state.as_deref().unwrap_or_default());
        body
    }
}

/// This run's creations: their keys and their shaders' hashes, and what
/// of them is not looked up in the files yet (records by key, containers
/// by hash); and the pipelines a draw asked a quad mask variant of.
#[derive(Default)]
struct Noted {
    keys: HashSet<String>,
    fresh: Vec<(String, Vec<u8>)>,
    shaders: HashSet<String>,
    fresh_shaders: Vec<FreshShader>,
    quads: HashSet<String>,
    fresh_quads: Vec<String>,
}

/// A container waiting for its first save. The shader table already owns its
/// bytes for the life of the process: the writer can keep a reference and
/// borrow them, rather than take another copy while the note lock is held.
/// With sharing off, the note owns the bytes as before, with the shader's
/// logged hash in the first 16 bytes of its inline hash buffer.
enum FreshShader {
    Shared(Arc<Shader>),
    Owned([u8; 32], Vec<u8>),
}

impl FreshShader {
    fn new(shader: &Arc<Shader>, share: bool) -> Self {
        if share {
            Self::Shared(Arc::clone(shader))
        } else {
            let mut hash = [0; 32];
            hash[..16].copy_from_slice(shader.hash.as_bytes());
            Self::Owned(hash, shader.container.clone())
        }
    }

    fn hash(&self) -> &str {
        match self {
            Self::Shared(shader) => &shader.hash,
            Self::Owned(hash, _) => std::str::from_utf8(&hash[..16]).expect("the logged shader hash is hex"),
        }
    }

    fn container(&self) -> &[u8] {
        match self {
            Self::Shared(shader) => &shader.container,
            Self::Owned(_, container) => container,
        }
    }
}

static NOTED: Mutex<Option<Noted>> = Mutex::new(None);

/// The title created the pipeline with `key`, described by `record`, of
/// `shaders`: put aside for the next save, with the containers of its
/// shaders, if this run has not seen the key. Nothing is kept without a
/// cache folder.
pub(crate) fn note(key: &str, record: &Record, shaders: &[Arc<Shader>]) {
    if super::blobs::dir().is_none() {
        return;
    }
    let share = super::share_created_shaders();
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Noted::default);
    if noted.keys.insert(key.to_owned()) {
        noted.fresh.push((key.to_owned(), record.body()));
        for s in shaders {
            if noted.shaders.insert(s.hash.clone()) {
                noted.fresh_shaders.push(FreshShader::new(s, share));
            }
        }
    }
}

/// A draw asked for the quad mask variant of the pipeline with `key`.
pub(crate) fn note_quad(key: &str) {
    if super::blobs::dir().is_none() {
        return;
    }
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Noted::default);
    if noted.quads.insert(key.to_owned()) {
        noted.fresh_quads.push(key.to_owned());
    }
}

/// Whether anything waits for a save.
pub(crate) fn waiting() -> bool {
    NOTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|n| !n.fresh.is_empty() || !n.fresh_shaders.is_empty() || !n.fresh_quads.is_empty())
}

/// The files as the saves of this run know them: the keys of the list's
/// records, the hashes of the stored containers, each file's length up to
/// its last whole record, and the pipelines with a quad mask variant.
struct Disk {
    keys: HashSet<String>,
    whole: u64,
    shaders: HashSet<String>,
    shaders_whole: u64,
    quads: HashSet<String>,
}

static DISK: Mutex<Option<Disk>> = Mutex::new(None);

/// Writes `bodies`, each behind its length, at `whole` of the file at
/// `path` (behind `tag` in a new file); the file's length then.
fn append<'a>(path: &Path, whole: u64, tag: &[u8; 8], bodies: impl IntoIterator<Item = &'a [u8]>) -> std::io::Result<u64> {
    let mut out = Vec::new();
    if whole == 0 {
        out.extend_from_slice(tag);
    }
    for body in bodies {
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
    }
    let mut file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
    file.set_len(whole)?;
    file.seek(SeekFrom::End(0))?;
    file.write_all(&out)?;
    file.sync_data()?;
    Ok(whole + out.len() as u64)
}

/// Appends what was put aside and the files lack: the containers first,
/// so that the list names no shader the store has not. How many creations
/// it wrote and how many the list holds then; `None` with no cache folder
/// or nothing put aside. What a failed write leaves unwritten is put aside
/// again.
pub(crate) fn save() -> Option<std::io::Result<(usize, usize)>> {
    save_in(super::blobs::dir()?, &DISK, &NOTED, super::stream_shader_index())
}

fn save_in(
    dir: &Path,
    disk: &Mutex<Option<Disk>>,
    noted: &Mutex<Option<Noted>>,
    stream_index: bool,
) -> Option<std::io::Result<(usize, usize)>> {
    // Held over the writes: one save at a time.
    let mut disk = disk.lock().unwrap_or_else(|e| e.into_inner());
    let (fresh, fresh_shaders, fresh_quads) = {
        let mut noted = noted.lock().unwrap_or_else(|e| e.into_inner());
        let noted = noted.as_mut()?;
        (
            std::mem::take(&mut noted.fresh),
            std::mem::take(&mut noted.fresh_shaders),
            std::mem::take(&mut noted.fresh_quads),
        )
    };
    if fresh.is_empty() && fresh_shaders.is_empty() && fresh_quads.is_empty() {
        return None;
    }
    let put_back = |new_shaders, new, new_quads: Vec<String>| {
        if let Some(noted) = noted.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            noted.fresh_shaders.extend::<Vec<_>>(new_shaders);
            noted.fresh.extend::<Vec<_>>(new);
            noted.fresh_quads.extend(new_quads);
        }
    };
    let disk = match disk.as_mut() {
        Some(disk) => disk,
        None => {
            let (shaders, shaders_whole) = match read_shader_index(&dir.join(SHADERS_FILE), stream_index) {
                Ok(index) => index,
                Err(e) => {
                    put_back(fresh_shaders, fresh, fresh_quads);
                    return Some(Err(e));
                }
            };
            let (records, whole) = parse(&std::fs::read(dir.join(FILE)).unwrap_or_default());
            disk.insert(Disk {
                keys: records.iter().map(Listed::key).collect(),
                whole,
                shaders,
                shaders_whole,
                quads: quads_in(dir),
            })
        }
    };
    let new_shaders: Vec<_> = fresh_shaders.into_iter().filter(|shader| !disk.shaders.contains(shader.hash())).collect();
    let new: Vec<_> = fresh.into_iter().filter(|(key, _)| !disk.keys.contains(key)).collect();
    let new_quads: Vec<_> = fresh_quads.into_iter().filter(|key| !disk.quads.contains(key)).collect();
    if !new_shaders.is_empty() {
        match append(&dir.join(SHADERS_FILE), disk.shaders_whole, SHADERS_TAG, new_shaders.iter().map(FreshShader::container)) {
            Ok(whole) => {
                disk.shaders_whole = whole;
                disk.shaders.extend(new_shaders.into_iter().map(|shader| shader.hash().to_owned()));
            }
            Err(e) => {
                put_back(new_shaders, new, new_quads);
                return Some(Err(e));
            }
        }
    }
    if !new.is_empty() {
        match append(&dir.join(FILE), disk.whole, TAG, new.iter().map(|(_, body)| body.as_slice())) {
            Ok(whole) => disk.whole = whole,
            Err(e) => {
                put_back(Vec::new(), new, new_quads);
                return Some(Err(e));
            }
        }
    }
    let count = new.len();
    disk.keys.extend(new.into_iter().map(|(key, _)| key));
    if !new_quads.is_empty() {
        let written = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(QUADS_FILE)).and_then(|mut file| {
            file.write_all(new_quads.iter().map(|key| format!("{key}\n")).collect::<String>().as_bytes())
        });
        match written {
            Ok(()) => disk.quads.extend(new_quads),
            Err(e) => {
                put_back(Vec::new(), Vec::new(), new_quads);
                return Some(Err(e));
            }
        }
    }
    Some(Ok((count, disk.keys.len())))
}

fn read_shader_index(path: &Path, stream: bool) -> io::Result<(HashSet<String>, u64)> {
    if !stream {
        return match std::fs::read(path) {
            Ok(bytes) => {
                let (stored, whole) = parse_shaders(&bytes);
                Ok((stored.into_keys().collect(), whole))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok((HashSet::new(), 0)),
            Err(e) => Err(e),
        };
    }
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((HashSet::new(), 0)),
        Err(e) => return Err(e),
    };
    let size = file.metadata()?.len();
    scan_shader_index(io::BufReader::new(file), size)
}

/// The store has lengths but no hashes. Feed each complete container to
/// BLAKE3 in pieces, without keeping any container bytes in the index.
/// The next save writes from `whole`: a short tail can be replaced, but
/// a failed read must not make the writer truncate the store there.
fn scan_shader_index(mut reader: impl Read, size: u64) -> io::Result<(HashSet<String>, u64)> {
    fn complete(reader: &mut impl Read, bytes: &mut [u8]) -> io::Result<bool> {
        match reader.read_exact(bytes) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
            Err(e) => Err(e),
        }
    }

    let mut stored = HashSet::new();
    let mut tag = [0; SHADERS_TAG.len()];
    if size < tag.len() as u64 || !complete(&mut reader, &mut tag)? || &tag != SHADERS_TAG {
        return Ok((stored, 0));
    }
    let mut whole = tag.len() as u64;
    let mut buffer = [0; 64 << 10];
    'records: while size - whole >= 4 {
        let mut len = [0; 4];
        if !complete(&mut reader, &mut len)? {
            break;
        }
        let len = u64::from(u32::from_le_bytes(len));
        if len > size - whole - 4 {
            break;
        }
        let mut hash = blake3::Hasher::new();
        let mut left = len;
        while left != 0 {
            let chunk = left.min(buffer.len() as u64) as usize;
            let bytes = &mut buffer[..chunk];
            if !complete(&mut reader, bytes)? {
                break 'records;
            }
            hash.update(bytes);
            left -= chunk as u64;
        }
        stored.insert(hash.finalize().to_hex()[..16].to_owned());
        whole += 4 + len;
    }
    Ok((stored, whole))
}

/// The stored containers of a file's bytes by their hash as logged, and
/// the length up to the last whole one.
fn parse_shaders(bytes: &[u8]) -> (HashMap<String, Vec<u8>>, u64) {
    let mut stored = HashMap::new();
    if !bytes.starts_with(SHADERS_TAG) {
        return (stored, 0);
    }
    let mut at = Reader(&bytes[SHADERS_TAG.len()..]);
    let mut whole = SHADERS_TAG.len();
    while let Some(container) = at.u32().and_then(|len| at.bytes(len as usize)) {
        whole += 4 + container.len();
        stored.insert(blake3::hash(container).to_hex()[..16].to_owned(), container.to_vec());
    }
    (stored, whole as u64)
}

/// The container of every shader a listed creation names, by its hash as
/// logged; empty with no cache folder or no file.
pub(crate) fn containers() -> HashMap<String, Vec<u8>> {
    let Some(dir) = super::blobs::dir() else { return HashMap::new() };
    containers_in(dir, super::stream_shader_read())
}

fn containers_in(dir: &Path, stream: bool) -> HashMap<String, Vec<u8>> {
    let path = dir.join(SHADERS_FILE);
    if !stream {
        return parse_shaders(&std::fs::read(path).unwrap_or_default()).0;
    }
    let read = || {
        let file = std::fs::File::open(path)?;
        let size = file.metadata()?.len();
        scan_shader_containers(io::BufReader::with_capacity(64 << 10, file), size)
    };
    read().unwrap_or_default()
}

/// Read each record into the buffer the full-history replay will keep,
/// without holding a second copy of the whole store. A short tail leaves
/// the complete records usable; any other I/O error discards the read.
fn scan_shader_containers(mut reader: impl Read, size: u64) -> io::Result<HashMap<String, Vec<u8>>> {
    fn complete(reader: &mut impl Read, bytes: &mut [u8]) -> io::Result<bool> {
        match reader.read_exact(bytes) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
            Err(e) => Err(e),
        }
    }

    let mut stored = HashMap::new();
    let mut tag = [0; SHADERS_TAG.len()];
    if size < tag.len() as u64 || !complete(&mut reader, &mut tag)? || &tag != SHADERS_TAG {
        return Ok(stored);
    }
    let mut whole = tag.len() as u64;
    while size - whole >= 4 {
        let mut len = [0; 4];
        if !complete(&mut reader, &mut len)? {
            break;
        }
        let len = u64::from(u32::from_le_bytes(len));
        if len > size - whole - 4 {
            break;
        }
        let mut body = vec![0u8; len as usize];
        if !complete(&mut reader, &mut body)? {
            break;
        }
        stored.insert(blake3::hash(&body).to_hex()[..16].to_owned(), body);
        whole += 4 + len;
    }
    Ok(stored)
}

/// The hot replay needs only a few shader containers. Read that store a
/// record at a time rather than copying all the title's shaders into
/// memory again; stop when they have been found or the gate has closed.
/// Its existing format does not store the hash, so scan in file order.
/// Report each match as it arrives so the gate can close on time even
/// when a later shader is missing or near the end of the store.
pub(super) fn containers_for(
    wanted: &HashSet<&str>,
    closed: &std::sync::atomic::AtomicBool,
    found: impl FnMut(&str, &HashMap<String, Vec<u8>>),
) -> HashMap<String, Vec<u8>> {
    let Some(dir) = super::blobs::dir() else { return HashMap::new() };
    let Ok(file) = std::fs::File::open(dir.join(SHADERS_FILE)) else { return HashMap::new() };
    let Ok(metadata) = file.metadata() else { return HashMap::new() };
    scan_containers(std::io::BufReader::new(file), metadata.len(), wanted, closed, found)
}

fn scan_containers(
    mut reader: impl std::io::Read,
    len: u64,
    wanted: &HashSet<&str>,
    closed: &std::sync::atomic::AtomicBool,
    mut found: impl FnMut(&str, &HashMap<String, Vec<u8>>),
) -> HashMap<String, Vec<u8>> {
    use std::sync::atomic::Ordering::Relaxed;
    let mut stored = HashMap::new();
    let mut left = len.saturating_sub(SHADERS_TAG.len() as u64);
    let mut tag = [0; SHADERS_TAG.len()];
    if reader.read_exact(&mut tag).is_err() || &tag != SHADERS_TAG {
        return stored;
    }
    let mut buffer = Vec::new();
    while stored.len() < wanted.len() && left >= 4 && !closed.load(Relaxed) {
        let mut len = [0; 4];
        if reader.read_exact(&mut len).is_err() {
            break;
        }
        let len = u32::from_le_bytes(len) as usize;
        left -= 4;
        if len as u64 > left {
            break;
        }
        left -= len as u64;
        buffer.resize(len, 0);
        if reader.read_exact(&mut buffer).is_err() {
            break;
        }
        let hash = blake3::hash(&buffer).to_hex();
        let hash = &hash[..16];
        if wanted.contains(hash) && !stored.contains_key(hash) {
            stored.insert(hash.to_owned(), buffer.clone());
            found(hash, &stored);
        }
    }
    stored
}

#[cfg(test)]
#[test]
fn shader_scan_can_close_before_later_matches() {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    let mut bytes = SHADERS_TAG.to_vec();
    let hashes = [b"first".as_slice(), b"later".as_slice()].map(|shader| {
        bytes.extend((shader.len() as u32).to_le_bytes());
        bytes.extend(shader);
        blake3::hash(shader).to_hex()[..16].to_owned()
    });
    let wanted = hashes.iter().map(String::as_str).collect();
    let closed = AtomicBool::new(false);
    let stored = scan_containers(bytes.as_slice(), bytes.len() as u64, &wanted, &closed, |hash, stored| {
        assert_eq!(hash, hashes[0]);
        assert_eq!(stored[hash].as_slice(), b"first");
        closed.store(true, Relaxed);
    });
    assert!(closed.load(Relaxed));
    assert_eq!(stored.len(), 1);
}

#[cfg(test)]
struct Scratch(std::path::PathBuf);

#[cfg(test)]
impl Scratch {
    fn new() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "larp-created-shaders-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
            NEXT.fetch_add(1, Relaxed),
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

#[cfg(test)]
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
#[test]
fn shader_container_read_matches_the_body_parser() {
    let scratch = Scratch::new();
    let file = scratch.0.join(SHADERS_FILE);
    for stream in [true, false] {
        assert!(containers_in(&scratch.0, stream).is_empty());
    }

    let large = vec![42; (64 << 10) + 37];
    let mut records = SHADERS_TAG.to_vec();
    for body in [b"a".as_slice(), &large, b"", b"a"] {
        records.extend((body.len() as u32).to_le_bytes());
        records.extend(body);
    }
    let partial_length = [&records[..], &[5, 0]].concat();
    let partial_body = [&records[..], &[5, 0, 0, 0, b'x', b'y']].concat();
    let oversized = [&records[..], &u32::MAX.to_le_bytes()].concat();
    assert_eq!(parse_shaders(&records).0.len(), 3);
    for bytes in [
        b"".as_slice(),
        b"VICPSHD",
        b"VICPSHD2",
        SHADERS_TAG,
        &records,
        &partial_length,
        &partial_body,
        &oversized,
    ] {
        std::fs::write(&file, bytes).unwrap();
        let expected = parse_shaders(bytes).0;
        for stream in [true, false] {
            assert_eq!(containers_in(&scratch.0, stream), expected);
        }
    }
}

#[cfg(test)]
#[test]
fn shader_container_read_distinguishes_short_reads_from_io_errors() {
    let bytes = [SHADERS_TAG.as_slice(), &[1, 0, 0, 0, b'a'], &[2, 0, 0, 0, b'b', b'c']].concat();
    for cut in [3, 15, 18] {
        let short = &bytes[..cut];
        assert_eq!(scan_shader_containers(short, bytes.len() as u64).unwrap(), parse_shaders(short).0);
        assert_eq!(
            scan_shader_containers(short.chain(FailedRead), bytes.len() as u64).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    struct FailedRead;
    impl Read for FailedRead {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::PermissionDenied.into())
        }
    }
}

#[cfg(test)]
#[test]
fn shader_index_matches_the_body_parser() {
    let scratch = Scratch::new();
    let file = scratch.0.join(SHADERS_FILE);
    for stream in [true, false] {
        assert_eq!(read_shader_index(&file, stream).unwrap(), (HashSet::new(), 0));
    }
    let large = vec![42; (64 << 10) + 37];
    let mut records = SHADERS_TAG.to_vec();
    for body in [b"a".as_slice(), &large, b"", b"a"] {
        records.extend((body.len() as u32).to_le_bytes());
        records.extend(body);
    }
    for bytes in [b"".as_slice(), b"VICPSHD", b"VICPSHD2", SHADERS_TAG, &records] {
        std::fs::write(&file, bytes).unwrap();
        let (stored, whole) = parse_shaders(bytes);
        let expected = (stored.into_keys().collect(), whole);
        for stream in [true, false] {
            assert_eq!(read_shader_index(&file, stream).unwrap(), expected);
        }
    }
}

#[cfg(test)]
#[test]
fn first_save_replaces_incomplete_shader_records() {
    let scratch = Scratch::new();
    let file = scratch.0.join(SHADERS_FILE);
    let shader = |container: &[u8]| {
        Arc::new(Shader {
            stage: "compute",
            hash: blake3::hash(container).to_hex()[..16].to_owned(),
            container: container.to_vec(),
            translated: Default::default(),
            quad: Default::default(),
        })
    };
    let [stored, new] = [shader(b"stored"), shader(b"new")];
    let mut prefix = SHADERS_TAG.to_vec();
    prefix.extend((stored.container.len() as u32).to_le_bytes());
    prefix.extend(&stored.container);
    let tails = [&[5, 0][..], &[5, 0, 0, 0, b'x', b'y'], &u32::MAX.to_le_bytes()];
    for (prefix, tail) in std::iter::once((&[][..], &SHADERS_TAG[..5]))
        .chain(tails.into_iter().map(|tail| (prefix.as_slice(), tail)))
    {
        let bytes = [prefix, tail].concat();
        std::fs::write(&file, &bytes).unwrap();
        let (stored_at_start, whole) = parse_shaders(&bytes);
        assert_eq!(whole, prefix.len() as u64);
        assert_eq!(read_shader_index(&file, true).unwrap(), (stored_at_start.into_keys().collect(), whole));

        let disk = Mutex::new(None);
        let noted = Mutex::new(Some(Noted {
            fresh_shaders: vec![FreshShader::new(&stored, true), FreshShader::new(&new, true)],
            ..Noted::default()
        }));
        assert_eq!(save_in(&scratch.0, &disk, &noted, true).unwrap().unwrap(), (0, 0));

        let mut expected = SHADERS_TAG.to_vec();
        for s in [&stored, &new] {
            expected.extend((s.container.len() as u32).to_le_bytes());
            expected.extend(&s.container);
        }
        assert_eq!(std::fs::read(&file).unwrap(), expected);
    }
}

#[cfg(test)]
#[test]
fn shader_index_distinguishes_short_reads_from_io_errors() {
    let bytes = [SHADERS_TAG.as_slice(), &[1, 0, 0, 0, b'a'], &[2, 0, 0, 0, b'b', b'c']].concat();
    for cut in [3, 15, 18] {
        let (stored, whole) = parse_shaders(&bytes[..cut]);
        let short = &bytes[..cut];
        assert_eq!(scan_shader_index(short, bytes.len() as u64).unwrap(), (stored.into_keys().collect(), whole));
        assert_eq!(
            scan_shader_index(short.chain(FailedRead), bytes.len() as u64).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    struct FailedRead;
    impl Read for FailedRead {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::PermissionDenied.into())
        }
    }
}

#[cfg(test)]
#[test]
fn shared_and_owned_shaders_save_the_same_bytes_and_retry_unwritten_records() {
    let scratch = Scratch::new();
    let [stored, new] = [b"stored".as_slice(), b"new".as_slice()].map(|container| {
        Arc::new(Shader {
            stage: "compute",
            hash: blake3::hash(container).to_hex()[..16].to_owned(),
            container: container.to_vec(),
            translated: Default::default(),
            quad: Default::default(),
        })
    });
    let mut record = Record::new(false);
    record.shader(&new);
    let body = record.body();
    let mut expected_shaders = SHADERS_TAG.to_vec();
    for shader in [&stored, &new] {
        expected_shaders.extend_from_slice(&(shader.container.len() as u32).to_le_bytes());
        expected_shaders.extend_from_slice(&shader.container);
    }
    let mut expected_records = TAG.to_vec();
    expected_records.extend_from_slice(&(body.len() as u32).to_le_bytes());
    expected_records.extend_from_slice(&body);

    for share in [true, false] {
        let dir = scratch.0.join(if share { "shared" } else { "owned" });
        std::fs::create_dir(&dir).unwrap();
        let shaders_file = dir.join(SHADERS_FILE);
        let records_file = dir.join(FILE);
        let disk = Mutex::new(None);
        let noted = Mutex::new(Some(Noted {
            fresh_shaders: vec![FreshShader::new(&stored, share)],
            ..Noted::default()
        }));
        assert_eq!(save_in(&dir, &disk, &noted, true).unwrap().unwrap(), (0, 0));
        let previous = dir.join("previous");
        std::fs::rename(&shaders_file, &previous).unwrap();
        std::fs::create_dir(&shaders_file).unwrap();
        {
            let fresh = FreshShader::new(&new, share);
            assert_eq!(std::ptr::eq(fresh.container(), new.container.as_slice()), share);
            let mut lock = noted.lock().unwrap();
            let noted = lock.as_mut().unwrap();
            noted.fresh_shaders.extend([FreshShader::new(&stored, share), fresh]);
            noted.fresh.push(("pipeline".to_owned(), body.clone()));
        }
        assert!(save_in(&dir, &disk, &noted, true).unwrap().is_err());
        assert!(!records_file.exists());
        {
            let lock = noted.lock().unwrap();
            let noted = lock.as_ref().unwrap();
            assert_eq!(noted.fresh_shaders.len(), 1);
            assert_eq!(noted.fresh_shaders[0].hash(), new.hash);
            assert_eq!(noted.fresh.len(), 1);
        }

        std::fs::remove_dir(&shaders_file).unwrap();
        std::fs::rename(&previous, &shaders_file).unwrap();
        std::fs::create_dir(&records_file).unwrap();
        assert!(save_in(&dir, &disk, &noted, true).unwrap().is_err());
        assert_eq!(std::fs::read(&shaders_file).unwrap(), expected_shaders);
        assert!(noted.lock().unwrap().as_ref().unwrap().fresh_shaders.is_empty());

        std::fs::remove_dir(&records_file).unwrap();
        assert_eq!(save_in(&dir, &disk, &noted, true).unwrap().unwrap(), (1, 1));
        assert_eq!(std::fs::read(&shaders_file).unwrap(), expected_shaders);
        assert_eq!(std::fs::read(&records_file).unwrap(), expected_records);
        assert!(save_in(&dir, &disk, &noted, true).is_none());
    }
}

/// The keys of the pipelines a draw of some run asked a quad mask variant
/// of.
pub(crate) fn quads() -> HashSet<String> {
    let Some(dir) = super::blobs::dir() else { return HashSet::new() };
    quads_in(dir)
}

fn quads_in(dir: &Path) -> HashSet<String> {
    let listed = std::fs::read_to_string(dir.join(QUADS_FILE)).unwrap_or_default();
    listed.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect()
}

/// One creation read back from the file.
pub(crate) struct Listed {
    /// Stage and container hash, as `Shader` has them.
    pub(crate) shaders: Vec<(&'static str, String)>,
    /// A stream's subobjects, type and data; `None` if it was no stream.
    state: Option<Vec<(u32, Vec<u8>)>>,
}

impl Listed {
    /// The graphics state the title's call made of these subobjects.
    pub(crate) fn graphics(&self) -> Option<Box<GraphicsState>> {
        let mut graphics = Box::new(GraphicsState::default());
        for (kind, data) in self.state.as_ref()? {
            if *kind == INPUT_LAYOUT {
                let Some((names, elements)) = input_layout(data) else { continue };
                let layout =
                    D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: elements.as_ptr(), NumElements: elements.len() as u32 };
                let mut subobject = [0u64; 3];
                subobject[0] = u64::from(*kind);
                // SAFETY: the layout fits at +8 of the 24 bytes; the state
                // copies the elements and their names (`names` and
                // `elements` live until after the call).
                unsafe {
                    subobject.as_mut_ptr().cast::<u8>().add(8).cast::<D3D12_INPUT_LAYOUT_DESC>().write_unaligned(layout);
                    graphics.read(*kind, subobject.as_ptr().cast());
                }
                drop(names);
            } else {
                // The type, then the data as the title had it at +4; the
                // room of the largest subobject, so a short record reads
                // zeros.
                let mut subobject = [0u8; 4 + 336];
                subobject[..4].copy_from_slice(&kind.to_le_bytes());
                let len = data.len().min(336);
                subobject[4..4 + len].copy_from_slice(&data[..len]);
                // SAFETY: a whole subobject of any type the state reads.
                unsafe { graphics.read(*kind, subobject.as_ptr()) };
            }
        }
        Some(graphics)
    }

    /// The key the title pipeline has across runs (`make::key_of`).
    pub(crate) fn key(&self) -> String {
        super::make::key_of(self.shaders.iter().map(|(stage, hash)| (*stage, hash.as_str())), self.graphics().as_deref())
    }
}

/// An input layout's names and elements from a record's data.
fn input_layout(data: &[u8]) -> Option<(Vec<CString>, Vec<D3D12_INPUT_ELEMENT_DESC>)> {
    let mut at = Reader(data);
    let count = at.u32()?;
    let mut names = Vec::new();
    let mut fields = Vec::new();
    for _ in 0..count {
        let len = at.u32()? as usize;
        names.push(CString::new(at.bytes(len)?).ok()?);
        fields.push([at.u32()?, at.u32()?, at.u32()?, at.u32()?, at.u32()?, at.u32()?]);
    }
    let elements = names
        .iter()
        .zip(fields)
        .map(|(name, f)| D3D12_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR(name.as_ptr().cast()),
            SemanticIndex: f[0],
            Format: DXGI_FORMAT(f[1] as i32),
            InputSlot: f[2],
            AlignedByteOffset: f[3],
            InputSlotClass: D3D12_INPUT_CLASSIFICATION(f[4] as i32),
            InstanceDataStepRate: f[5],
        })
        .collect();
    Some((names, elements))
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(taken)
    }

    fn u8(&mut self) -> Option<u8> {
        self.bytes(1).map(|b| b[0])
    }

    fn u32(&mut self) -> Option<u32> {
        self.bytes(4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.bytes(8).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes)
    }
}

/// One record's body.
fn listed(body: &[u8]) -> Option<Listed> {
    let mut at = Reader(body);
    let mut shaders = Vec::new();
    for _ in 0..at.u8()? {
        let stage = *STAGES.get(usize::from(at.u8()?))?;
        shaders.push((stage, format!("{:016x}", at.u64()?)));
    }
    let state = match at.u8()? {
        0 => None,
        _ => {
            let mut state = Vec::new();
            while !at.0.is_empty() {
                let kind = at.u32()?;
                let len = at.u32()? as usize;
                state.push((kind, at.bytes(len)?.to_vec()));
            }
            Some(state)
        }
    };
    Some(Listed { shaders, state })
}

/// The records of a file's bytes, and the length up to the last whole one
/// (0 for a file of another tag, or none).
fn parse(bytes: &[u8]) -> (Vec<Listed>, u64) {
    let mut records = Vec::new();
    if !bytes.starts_with(TAG) {
        return (records, 0);
    }
    let mut at = Reader(&bytes[TAG.len()..]);
    let mut whole = TAG.len();
    while let Some(record) = at.u32().and_then(|len| Some((len, at.bytes(len as usize)?))).and_then(|(len, body)| {
        listed(body).map(|l| (len, l))
    }) {
        whole += 4 + record.0 as usize;
        records.push(record.1);
    }
    (records, whole as u64)
}

/// Every creation the file holds; empty with no cache
/// folder or no file.
pub(crate) fn list() -> Vec<Listed> {
    let Some(dir) = super::blobs::dir() else { return Vec::new() };
    parse(&std::fs::read(dir.join(FILE)).unwrap_or_default()).0
}

/// A first-use trace cannot be replayed if either of the stores it names
/// has been deleted. Keep the full warmup in that case while rebuilding it.
pub(super) fn can_replay(dir: &Path) -> bool {
    [FILE, SHADERS_FILE].into_iter().all(|name| dir.join(name).is_file())
}
