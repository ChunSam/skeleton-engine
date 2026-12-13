#[cfg(not(target_arch = "wasm32"))]
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chacha20poly1305::{
    aead::{Aead, KeyInit},
    ChaCha20Poly1305, Key, Nonce,
};
use rand::{rngs::OsRng, RngCore};
use serde::{de::DeserializeOwned, Serialize};

// AEAD core (magic, nonce, cipher, encrypt/decrypt) is cross-platform. Only the *storage*
// backend differs per target: a file on native, a hex-encoded string in `localStorage` on wasm.
const SAVE_MAGIC: &[u8; 9] = b"R2DAEAD01";
const NONCE_LEN: usize = 12;
const SAVE_KEY_BYTES: [u8; 32] = [
    0x52, 0x32, 0x44, 0x45, 0x2d, 0x53, 0x41, 0x56, 0x45, 0x2d, 0x41, 0x45, 0x41, 0x44, 0x2d, 0x4b,
    0x31, 0x9f, 0x6c, 0x21, 0xb8, 0x43, 0xd0, 0x75, 0xe2, 0x0a, 0x5c, 0x99, 0x13, 0xfe, 0x67, 0x2b,
];

/// AEAD key used to encrypt and authenticate save files.
///
/// A key embedded in a client binary is not a secret against a determined user. Use
/// [`SaveKey`] to separate saves between builds/users and to detect tampering, not
/// as a complete secret-protection boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveKey(pub [u8; 32]);

impl SaveKey {
    /// Built-in compatibility key used by [`save`] and [`load`].
    ///
    /// This default key is public by construction because it ships in the binary.
    pub const DEFAULT: Self = Self(SAVE_KEY_BYTES);
}

/// Save/load error type.
#[derive(Debug)]
pub enum SaveError {
    Io(io::Error),
    Ron(String),
    Corrupted,
    /// The operation isn't available in the current environment (e.g. no `localStorage`), or a
    /// save is tagged with a schema version newer than the migrator knows, or with an envelope
    /// format this build does not know.
    Unsupported,
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SaveError::Io(e) => write!(f, "IO error: {e}"),
            SaveError::Ron(s) => write!(f, "RON error: {s}"),
            SaveError::Corrupted => write!(f, "Save file is corrupted or has been tampered with"),
            SaveError::Unsupported => {
                write!(
                    f,
                    "Operation not supported in this environment (no storage, or a future save version or format)"
                )
            }
        }
    }
}

impl std::error::Error for SaveError {}

impl From<io::Error> for SaveError {
    fn from(e: io::Error) -> Self {
        SaveError::Io(e)
    }
}

/// Strips any `..`, absolute-root, or drive-prefix components from a path string,
/// keeping only the `Normal` (plain name) segments.  This prevents path-traversal
/// when caller-supplied strings are joined into a trusted base directory.
///
/// Legitimate sub-directory separators are preserved (`"saves/slot1.sav"` → `"saves/slot1.sav"`);
/// only `..` and absolute/root escapes are removed.
fn sanitize_path_component(s: &str) -> PathBuf {
    use std::path::Component;
    PathBuf::from(s)
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(PathBuf::from(n)),
            // ParentDir (..), RootDir (/), Prefix (C:\) are all stripped.
            _ => None,
        })
        .collect()
}

/// Returns the save-file path under the OS standard data directory.
///
/// `app_name` and `file` are sanitized to remove any `..` components or absolute-path
/// escapes, so callers cannot traverse outside the data directory.
/// Legitimate subdirectories in `file` (e.g. `"saves/slot1.sav"`) are preserved.
///
/// On WASM returns a relative path `{app_name}/{file}` (filesystem not supported).
pub fn save_path(app_name: &str, file: &str) -> PathBuf {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let safe_app = sanitize_path_component(app_name);
        let safe_file = sanitize_path_component(file);
        dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(safe_app)
            .join(safe_file)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let safe_app = sanitize_path_component(app_name);
        let safe_file = sanitize_path_component(file);
        PathBuf::from(format!("{}/{}", safe_app.display(), safe_file.display()))
    }
}

/// Replaces `path` with `bytes` so that a reader — or the next launch after a crash — sees either
/// the whole old file or the whole new one, never a truncated mix.
///
/// The bytes go to a staging file **beside** `path` (same directory, so the final `rename` stays
/// on one filesystem and is atomic), are flushed with `sync_all`, and only then renamed over the
/// target; the directory is then synced, except on Windows. On any error the staging file is removed and the target is untouched.
///
/// The staging name is unique per call: `<file>.<pid>.<n>.tmp`. A fixed `<file>.tmp` used to be
/// shared by every writer of that path, so two concurrent saves of one slot could rename each
/// other's half-written file into place, and an unrelated `<file>.tmp` the user owned was
/// overwritten and then renamed away.
///
/// A crash between staging and rename leaves a `<file>.<pid>.<n>.tmp` behind. Each successful
/// write sweeps files of exactly that shape for the same target **once they are older than
/// [`STALE_STAGING`]**, so debris does not pile up the way a fixed name used to prevent, while a
/// concurrent writer's fresh staging file is left alone. A plain `<file>.tmp` is never touched.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    write_atomic_via(path, bytes, &staging_path(path), |f, b| f.write_all(b))?;
    #[cfg(not(windows))]
    sync_parent_dir(path);
    sweep_stale_staging(path);
    Ok(())
}

/// Flushes the directory entry, so the rename itself survives a power loss. A failure is logged,
/// not returned: the new file is already in place. Skipped on Windows, which cannot open a
/// directory to sync it.
#[cfg(not(any(target_arch = "wasm32", windows)))]
fn sync_parent_dir(path: &Path) {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    if let Err(e) = fs::File::open(dir).and_then(|d| d.sync_all()) {
        log::warn!("save: could not sync directory {}: {e}", dir.display());
    }
}

/// How old a staging file must be before a later write may sweep it. A write stages and renames
/// in well under a second, so ten minutes leaves every normally running writer alone. A writer
/// stalled longer than that between staging and rename loses its staging file: its rename fails
/// and it reports an error, with the target intact. A user-made file that happens to be named
/// exactly `<file>.<digits>.<digits>.tmp` and is older than this is deleted.
#[cfg(not(target_arch = "wasm32"))]
const STALE_STAGING: std::time::Duration = std::time::Duration::from_secs(600);

/// Best-effort removal of earlier `<file>.<pid>.<n>.tmp` staging files for `path` that are older
/// than [`STALE_STAGING`].
#[cfg(not(target_arch = "wasm32"))]
fn sweep_stale_staging(path: &Path) {
    let Some(name) = path.file_name() else {
        return;
    };
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let prefix = format!("{}.", name.to_string_lossy());
    for entry in entries.flatten() {
        let file = entry.file_name();
        let file = file.to_string_lossy();
        let stem = file
            .strip_prefix(prefix.as_str())
            .and_then(|rest| rest.strip_suffix(".tmp"));
        let stale = || {
            entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age >= STALE_STAGING)
        };
        if stem.is_some_and(is_staging_stem) && stale() {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// `"<digits>.<digits>"` — the middle of a name [`staging_path`] produces.
#[cfg(not(target_arch = "wasm32"))]
fn is_staging_stem(stem: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    matches!(stem.split_once('.'), Some((pid, n)) if digits(pid) && digits(n))
}

/// A staging path unique to this process and call; see [`write_atomic`].
#[cfg(not(target_arch = "wasm32"))]
fn staging_path(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{}.{n}.tmp", std::process::id()));
    PathBuf::from(name)
}

/// [`write_atomic`] with the staging path and the byte writer supplied, so a test can make the
/// staging fail on purpose — at creation, part-way through the bytes, or at the rename — and
/// check the target survives.
#[cfg(not(target_arch = "wasm32"))]
fn write_atomic_via(
    path: &Path,
    bytes: &[u8],
    tmp: &Path,
    write: impl FnOnce(&mut fs::File, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let staged = (|| {
        let mut f = fs::File::create(tmp)?;
        write(&mut f, bytes)?;
        f.sync_all()
    })();
    if let Err(e) = staged.and_then(|()| fs::rename(tmp, path)) {
        // Best effort: the staging file may not exist (create failed) — that is fine.
        let _ = fs::remove_file(tmp);
        return Err(e);
    }
    Ok(())
}

/// Creates the directory, serializes data to RON, encrypts with AEAD, and writes the file.
///
/// Uses [`SaveKey::DEFAULT`] for backwards compatibility. Prefer [`save_with_key`]
/// when the application can provide its own stable key material.
pub fn save<T: Serialize>(path: &Path, data: &T) -> Result<(), SaveError> {
    save_with_key(path, data, SaveKey::DEFAULT)
}

/// Creates the directory and saves data encrypted with AEAD using the specified key.
///
/// On wasm the encrypted blob is hex-encoded and stored in `localStorage` (keyed by the path
/// string) instead of a file. Note that `localStorage` is inspectable by the user — like the
/// native file, the embedded key offers tamper-detection and obfuscation, not true secrecy.
pub fn save_with_key<T: Serialize>(path: &Path, data: &T, key: SaveKey) -> Result<(), SaveError> {
    let plaintext = ron::ser::to_string_pretty(data, ron::ser::PrettyConfig::default())
        .map_err(|e| SaveError::Ron(e.to_string()))?;
    let encrypted = encrypt_save_bytes(plaintext.as_bytes(), key)?;
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        // Write-then-rename, never write-in-place. A crash, a kill, or a power loss part-way
        // through `fs::write` leaves a TRUNCATED file — and a truncated AEAD blob fails
        // authentication on load, so `load_with_key` reports it as `SaveError::Decrypt`
        // ("corrupted or tampered with") with no fallback and no previous version to fall back
        // to: the player's progress is simply gone, and the message blames tampering.
        //
        // `fs::rename` is atomic within a filesystem on POSIX and on Windows (`MoveFileEx`
        // replace semantics), so a reader sees either the whole old file or the whole new one.
        // See [`write_atomic`] for how the staging file is named.
        write_atomic(path, &encrypted)?;
        Ok(())
    }
    // wasm: localStorage holds strings → hex-encode the binary AEAD blob.
    #[cfg(target_arch = "wasm32")]
    {
        wasm_storage::set(&path.to_string_lossy(), &to_hex(&encrypted))
    }
}

/// Decrypts the save file and deserializes it from RON. Returns `Err(SaveError::Io(NotFound))` if the file is absent.
///
/// Uses [`SaveKey::DEFAULT`] for backwards compatibility. Prefer [`load_with_key`]
/// when loading saves written with [`save_with_key`].
pub fn load<T: DeserializeOwned>(path: &Path) -> Result<T, SaveError> {
    load_with_key(path, SaveKey::DEFAULT)
}

/// Decrypts the save with the specified key and deserializes it from RON. Returns
/// `Err(SaveError::Io(NotFound))` when the file (native) or `localStorage` key (wasm) is absent.
pub fn load_with_key<T: DeserializeOwned>(path: &Path, key: SaveKey) -> Result<T, SaveError> {
    #[cfg(not(target_arch = "wasm32"))]
    let bytes = fs::read(path)?;
    #[cfg(target_arch = "wasm32")]
    let bytes = match wasm_storage::get(&path.to_string_lossy())? {
        Some(hex) => from_hex(&hex).ok_or(SaveError::Corrupted)?,
        None => {
            return Err(SaveError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                "key not present in localStorage",
            )))
        }
    };
    let plaintext = decrypt_save_bytes(&bytes, key)?;
    let s = std::str::from_utf8(&plaintext).map_err(|_| SaveError::Corrupted)?;
    ron::from_str(s).map_err(|e| SaveError::Ron(e.to_string()))
}

/// Serializes `data` to pretty RON and writes it as **plain text** — no encryption, no
/// binary header.
///
/// Intended for design-time assets such as level files and prefabs that a level designer
/// should be able to open and edit in a text editor. For player saves (scores, settings)
/// use [`save`] / [`load`] instead.
pub fn write_ron<T: Serialize>(path: &Path, data: &T) -> Result<(), SaveError> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let text = ron::ser::to_string_pretty(data, ron::ser::PrettyConfig::default())
            .map_err(|e| SaveError::Ron(e.to_string()))?;
        // Scenes, prefabs and data tables are authored content: an in-place `fs::write` that
        // fails after truncating (disk full, killed editor) used to leave a partial file and no
        // previous version. Stage and rename, exactly like a player save.
        write_atomic(path, text.as_bytes())?;
        Ok(())
    }
    // wasm: persist the RON text to localStorage, keyed by the path string.
    #[cfg(target_arch = "wasm32")]
    {
        let text = ron::ser::to_string_pretty(data, ron::ser::PrettyConfig::default())
            .map_err(|e| SaveError::Ron(e.to_string()))?;
        wasm_storage::set(&path.to_string_lossy(), &text)
    }
}

/// Reads and deserializes a plain-text RON file written by [`write_ron`].
///
/// **Back-compat:** if the file starts with the encrypted-format magic bytes (`R2DAEAD01`)
/// it falls back to the AEAD-decrypting [`load`] path so files written by older engine
/// versions (pre-4.6) still load correctly.
///
/// Intended for design-time assets such as level files and prefabs. For player saves
/// (scores, settings) use [`save`] / [`load`] instead.
pub fn read_ron<T: DeserializeOwned>(path: &Path) -> Result<T, SaveError> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let bytes = fs::read(path)?;
        // If the file was written by the old encrypted path, fall back to decryption.
        if bytes.starts_with(SAVE_MAGIC) {
            let plaintext = decrypt_save_bytes(&bytes, SaveKey::DEFAULT)?;
            let s = std::str::from_utf8(&plaintext).map_err(|_| SaveError::Corrupted)?;
            return ron::from_str(s).map_err(|e| SaveError::Ron(e.to_string()));
        }
        let s = std::str::from_utf8(&bytes).map_err(|_| SaveError::Corrupted)?;
        ron::from_str(s).map_err(|e| SaveError::Ron(e.to_string()))
    }
    // wasm: read the value from localStorage. The value could be either:
    //   - A hex-encoded AEAD blob (written by the old `save()` path) → decrypt then parse.
    //   - A plain-text RON string (written by `write_ron()`) → parse directly.
    #[cfg(target_arch = "wasm32")]
    {
        match wasm_storage::get(&path.to_string_lossy())? {
            Some(s) => {
                // Try to decode as hex; if the resulting bytes start with SAVE_MAGIC it is an
                // encrypted blob that we fall back to decrypting (back-compat with old save()).
                if let Some(bytes) = from_hex(&s) {
                    if bytes.starts_with(SAVE_MAGIC) {
                        let plaintext = decrypt_save_bytes(&bytes, SaveKey::DEFAULT)?;
                        let ron_str =
                            std::str::from_utf8(&plaintext).map_err(|_| SaveError::Corrupted)?;
                        return ron::from_str(ron_str).map_err(|e| SaveError::Ron(e.to_string()));
                    }
                }
                // Not a hex AEAD blob — treat as plain-text RON.
                ron::from_str(&s).map_err(|e| SaveError::Ron(e.to_string()))
            }
            None => Err(SaveError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                "key not present in localStorage",
            ))),
        }
    }
}

/// Loads and decrypts the file if it exists; returns `T::default()` if absent. Decryption/parse errors propagate as-is.
pub fn load_or_default<T: DeserializeOwned + Default>(path: &Path) -> Result<T, SaveError> {
    match load(path) {
        Ok(v) => Ok(v),
        Err(SaveError::Io(e)) if e.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e),
    }
}

/// Returns whether the save exists. On wasm, whether the `localStorage` key is present.
pub fn exists(path: &Path) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        path.exists()
    }
    #[cfg(target_arch = "wasm32")]
    {
        wasm_storage::get(&path.to_string_lossy())
            .ok()
            .flatten()
            .is_some()
    }
}

/// Deletes the save. Returns `Ok(())` if it does not exist. On wasm, removes the `localStorage` key.
pub fn delete(path: &Path) -> Result<(), SaveError> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(SaveError::Io(e)),
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        wasm_storage::remove(&path.to_string_lossy())
    }
}

/// Lowercase-hex encode — wasm `localStorage` holds strings, so the binary AEAD blob is hex'd.
#[cfg(target_arch = "wasm32")]
fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(char::from_digit((b >> 4) as u32, 16).unwrap());
        s.push(char::from_digit((b & 0x0f) as u32, 16).unwrap());
    }
    s
}

/// Decode a hex string back to bytes; `None` on odd length or a non-hex digit.
#[cfg(target_arch = "wasm32")]
fn from_hex(s: &str) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i < bytes.len() {
        let hi = (bytes[i] as char).to_digit(16)?;
        let lo = (bytes[i + 1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
        i += 2;
    }
    Some(out)
}

/// Thin `localStorage` wrapper used by the wasm save paths. Both plain-text designer assets
/// (`write_ron` / `read_ron`) and encrypted player saves (`save` / `load`, hex-encoded) persist
/// here, keyed by the path string; `exists` / `delete` operate on the same keys.
#[cfg(target_arch = "wasm32")]
mod wasm_storage {
    use super::SaveError;

    fn storage() -> Result<web_sys::Storage, SaveError> {
        web_sys::window()
            .and_then(|w| w.local_storage().ok().flatten())
            .ok_or(SaveError::Unsupported)
    }

    pub fn get(key: &str) -> Result<Option<String>, SaveError> {
        storage()?.get_item(key).map_err(|_| SaveError::Unsupported)
    }

    pub fn set(key: &str, value: &str) -> Result<(), SaveError> {
        storage()?
            .set_item(key, value)
            .map_err(|_| SaveError::Unsupported)
    }

    pub fn remove(key: &str) -> Result<(), SaveError> {
        storage()?
            .remove_item(key)
            .map_err(|_| SaveError::Unsupported)
    }
}

fn cipher(key: SaveKey) -> ChaCha20Poly1305 {
    ChaCha20Poly1305::new(Key::from_slice(&key.0))
}

fn encrypt_save_bytes(plaintext: &[u8], key: SaveKey) -> Result<Vec<u8>, SaveError> {
    // OsRng works on both native and wasm (the latter via getrandom's `js` backend), unlike
    // `thread_rng()` which is not wired up on wasm.
    let mut nonce_bytes = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce_bytes);
    let ciphertext = cipher(key)
        .encrypt(Nonce::from_slice(&nonce_bytes), plaintext)
        .map_err(|_| SaveError::Corrupted)?;

    let mut out = Vec::with_capacity(SAVE_MAGIC.len() + NONCE_LEN + ciphertext.len());
    out.extend_from_slice(SAVE_MAGIC);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

fn decrypt_save_bytes(bytes: &[u8], key: SaveKey) -> Result<Vec<u8>, SaveError> {
    let header_len = SAVE_MAGIC.len() + NONCE_LEN;
    if bytes.len() <= header_len || !bytes.starts_with(SAVE_MAGIC) {
        return Err(SaveError::Corrupted);
    }

    let nonce = Nonce::from_slice(&bytes[SAVE_MAGIC.len()..header_len]);
    cipher(key)
        .decrypt(nonce, &bytes[header_len..])
        .map_err(|_| SaveError::Corrupted)
}

// ── Versioned save migration ─────────────────────────────────────────────────

mod migrate_value;

/// Internal envelope stored on disk by [`save_versioned`].
///
/// `format` selects how `data` encodes the payload:
/// - [`ENVELOPE_FORMAT_TEXT`] (written since 0.116): `data` is the payload's **RON text** —
///   full serde fidelity, including data-carrying enum variants that a [`ron::Value`] cannot
///   represent (EW-006). The load path parses it into a `ron::Value` only when migration steps
///   actually have to run.
/// - `0` / absent (saves written before 0.116): `data` is the payload parsed into a generic
///   [`ron::Value`] tree; loaded via the legacy path (which degrades enum variants to maps —
///   the reason the format changed).
#[derive(Serialize)]
struct VersionedEnvelope<'a> {
    version: u32,
    format: u32,
    data: &'a str,
}

/// Owned counterpart used during loading. `data` stays a [`ron::Value`] so **both** formats
/// parse: a text envelope reads it as `Value::String` holding the payload text, a legacy
/// envelope as the payload tree. `format` defaults to `0` (legacy) when the field is absent.
#[derive(serde::Deserialize)]
struct VersionedEnvelopeOwned {
    version: u32,
    #[serde(default)]
    format: u32,
    data: ron::Value,
}

/// Envelope `format` of a pre-0.116 tree envelope, which has no `format` field.
const ENVELOPE_FORMAT_LEGACY: u32 = 0;

/// Envelope `format` tag for payload-as-RON-text (see [`VersionedEnvelope`]).
const ENVELOPE_FORMAT_TEXT: u32 = 1;

/// A chain of save-schema migration steps.
///
/// Each step is a closure that transforms the raw [`ron::Value`] representing the
/// save payload from one schema version to the next. Steps must be registered in
/// ascending order starting from 0.
///
/// # Enum values
///
/// `ron::Value` has no enum variants, so a step sees one as a one-entry map keyed
/// `"$variant:<Name>"`. The entry holds `()` for a unit variant, a sequence for a tuple or
/// newtype variant (`Coin(5)` → `[5]`) and a map for a struct variant. A step that leaves these
/// maps alone leaves the enums intact; to add or rename a variant, build or rekey such a map.
/// `Option` is not affected.
///
/// Exception: variants named like RON keywords reach a step as plain values, not marker maps —
/// unit `None` as `Value::Option(None)`, newtype `Some(x)` as `Value::Option(Some(x))`, unit
/// `true` / `false` as `Value::Bool`, and unit `NaN` / `inf` as `Value::Number`. The final load
/// turns them back into variants when the target type is an enum.
///
/// # Integers above `i64::MAX`
///
/// `ron::Value` has no such integers either, so a step sees one as the one-entry map
/// `{"$u64:<digits>": ()}`, wherever it sits (a `u64` field, element, or map key). A step that
/// leaves it alone leaves the number intact. It is read back as a number only where the target
/// type asks for an integer; a map target keeps it as a map. Limits: an untagged, internally
/// tagged or flattened type, or a `ron::Value` field, receives the map; and an integer target
/// cannot tell your own map of exactly that shape from the number.
///
/// Saves written before 0.116 never held variant names, so none appear.
/// A limitation: a one-entry map of your own whose string key starts with `$variant:` cannot be
/// told apart from an enum variant in a step.
///
/// The *current schema version* equals the number of registered steps: zero steps
/// means version 0, one step means the migrator can upgrade version 0 → 1 and the
/// current version is 1, and so on.
///
/// # Example
///
/// ```rust,ignore
/// let migrator = SaveMigrator::new()
///     .step(0, |mut v| {
///         if let ron::Value::Map(ref mut m) = v {
///             m.insert(
///                 ron::Value::String("coins".into()),
///                 ron::Value::Number(ron::value::Number::new(0i64)),
///             );
///         }
///         v
///     });
/// assert_eq!(migrator.current_version(), 1);
/// ```
pub struct SaveMigrator {
    steps: Vec<Box<dyn Fn(ron::Value) -> ron::Value + Send + Sync>>,
}

impl SaveMigrator {
    /// Creates an empty migrator (current version = 0).
    pub fn new() -> Self {
        Self { steps: Vec::new() }
    }

    /// Registers the upgrade from schema version `from` to `from + 1`.
    ///
    /// Steps **must** be registered in order (`from = 0, 1, 2, …`).
    ///
    /// # Panics
    ///
    /// Panics if `from` does not equal the number of steps already registered,
    /// i.e. if steps are registered out of order.
    pub fn step(
        mut self,
        from: u32,
        f: impl Fn(ron::Value) -> ron::Value + Send + Sync + 'static,
    ) -> Self {
        let expected = self.steps.len() as u32;
        assert_eq!(
            from, expected,
            "SaveMigrator::step called out of order: expected from={expected}, got from={from}"
        );
        self.steps.push(Box::new(f));
        self
    }

    /// The schema version this migrator upgrades **to** (= number of registered steps).
    pub fn current_version(&self) -> u32 {
        self.steps.len() as u32
    }

    /// Applies all steps in `steps[stored_version .. current_version]` to `value`.
    fn migrate(&self, mut value: ron::Value, stored_version: u32) -> ron::Value {
        for step in &self.steps[stored_version as usize..] {
            value = step(value);
        }
        value
    }
}

impl Default for SaveMigrator {
    fn default() -> Self {
        Self::new()
    }
}

/// Saves `data` tagged with the given schema `version` using AEAD encryption
/// (same key as [`save`]).
///
/// The on-disk format is an encrypted RON envelope holding the payload as RON text, so any
/// serde-serializable payload round-trips with full fidelity — **including data-carrying enum
/// variants** (e.g. `Closed { reopen_day: u32 }`), which the pre-0.116 envelope silently lost.
/// Use [`load_migrated`] to load and automatically upgrade old saves.
/// Enums also survive migration; see [`SaveMigrator`] for how a step sees them.
///
/// On wasm the encrypted envelope is hex-encoded into `localStorage` (see [`save_with_key`]).
pub fn save_versioned<T: Serialize>(path: &Path, version: u32, data: &T) -> Result<(), SaveError> {
    save_versioned_with_key(path, version, data, SaveKey::DEFAULT)
}

/// Like [`save_versioned`] but encrypts with `key` instead of [`SaveKey::DEFAULT`].
///
/// Pair with [`load_migrated_with_key`] using the same key.
///
/// On wasm the encrypted envelope is hex-encoded into `localStorage` (see [`save_with_key`]).
pub fn save_versioned_with_key<T: Serialize>(
    path: &Path,
    version: u32,
    data: &T,
    key: SaveKey,
) -> Result<(), SaveError> {
    // Keep the payload as RON TEXT in the envelope. The pre-0.116 envelope parsed it into a
    // generic ron::Value tree, but ron::Value cannot represent enum variants — a data-carrying
    // enum (`Closed(reopen_day: 3)`) silently degraded to a bare map at save time and then
    // failed at load with "expected enum, found map" (EW-006). Text keeps full serde fidelity;
    // the load path only falls back to the Value hop when migration steps actually run.
    let ron_str = ron::ser::to_string(data).map_err(|e| SaveError::Ron(e.to_string()))?;
    let envelope = VersionedEnvelope {
        version,
        format: ENVELOPE_FORMAT_TEXT,
        data: &ron_str,
    };
    save_with_key(path, &envelope, key)
}

/// Loads an encrypted versioned save written by [`save_versioned`], applies
/// migration steps as needed, and deserializes the result into `T`.
///
/// If the file's stored version is **older** than `migrator.current_version()`,
/// each registered step from `stored_version` up to `current_version` is applied
/// in order before deserialization.
///
/// When the stored version already **equals** the current version (no steps to run), the
/// payload deserializes straight from its stored RON text with full serde fidelity — including
/// data-carrying enum variants (EW-006). When steps **do** run, the payload passes through the
/// [`ron::Value`] the steps operate on, with enum variants carried as the marker maps described
/// on [`SaveMigrator`]. Saves written before 0.116 (the tree envelope) load via the legacy path
/// unchanged.
///
/// # Errors
///
/// - [`SaveError::Unsupported`] if the stored version is **newer** than
///   `migrator.current_version()`, or the envelope format is unknown (save written by a future
///   build).
/// - [`SaveError::Corrupted`] / [`SaveError::Ron`] / [`SaveError::Io`] for the
///   usual decrypt or parse failures.
///
/// On wasm this reads the hex-encoded envelope from `localStorage` (see [`load_with_key`]).
pub fn load_migrated<T: DeserializeOwned>(
    path: &Path,
    migrator: &SaveMigrator,
) -> Result<T, SaveError> {
    load_migrated_with_key(path, migrator, SaveKey::DEFAULT)
}

/// Like [`load_migrated`] but decrypts with `key` instead of [`SaveKey::DEFAULT`].
///
/// Pair with [`save_versioned_with_key`] using the same key.
///
/// On wasm this reads the hex-encoded envelope from `localStorage` (see [`load_with_key`]).
pub fn load_migrated_with_key<T: DeserializeOwned>(
    path: &Path,
    migrator: &SaveMigrator,
    key: SaveKey,
) -> Result<T, SaveError> {
    let envelope: VersionedEnvelopeOwned = load_with_key(path, key)?;
    let stored = envelope.version;
    let current = migrator.current_version();
    if stored > current {
        return Err(SaveError::Unsupported);
    }
    match (envelope.format, envelope.data) {
        // Text envelope (0.116+): the payload is RON text. With no pending migration steps,
        // deserialize `T` straight from the text — no ron::Value hop, so data-carrying enum
        // variants round-trip (EW-006).
        (ENVELOPE_FORMAT_TEXT, ron::Value::String(text)) => {
            if stored == current {
                return ron::from_str::<T>(&text).map_err(|e| SaveError::Ron(e.to_string()));
            }
            // Migration steps operate on ron::Value (see [`SaveMigrator`]), which cannot
            // represent enum variants, so they travel through it as marker maps.
            let value = migrate_value::parse(&text).map_err(|e| SaveError::Ron(e.to_string()))?;
            migrate_value::from_value(migrator.migrate(value, stored))
                .map_err(|e| SaveError::Ron(e.to_string()))
        }
        // A text-format envelope whose payload is not a string was tampered with.
        (ENVELOPE_FORMAT_TEXT, _) => Err(SaveError::Corrupted),
        // Legacy tree envelope (pre-0.116 save) — the historical path.
        //
        // Drive serde deserialization directly from the ron::Value tree — avoids the
        // struct-syntax round-trip issue where re-serialising a Value::Map produces
        // `{"field": value}` instead of the `(field: value)` syntax RON expects for named
        // structs.
        (ENVELOPE_FORMAT_LEGACY, value) => migrator
            .migrate(value, stored)
            .into_rust::<T>()
            .map_err(|e| SaveError::Ron(e.to_string())),
        // A format written by a newer build: reading it as a legacy tree would misread it.
        _ => Err(SaveError::Unsupported),
    }
}

// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests;
