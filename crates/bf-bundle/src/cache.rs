//! Immutable, disposable build artifacts. Each entry is one atomically
//! published file, so a racing reader sees either a complete result or a miss.
use super::*;

pub fn root() -> PathBuf {
    if let Some(dir) = std::env::var_os("BF_CACHE_DIR") {
        return PathBuf::from(dir);
    }
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(home)
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(".blowfish/cache")
}

pub struct Key(Sha256);
impl Key {
    pub fn new() -> Self {
        let mut k = Self(Sha256::new());
        k.add(env!("BF_COMPILER_ID"));
        k
    }
    pub fn add(&mut self, bytes: impl AsRef<[u8]>) {
        let b = bytes.as_ref();
        self.0.update((b.len() as u64).to_le_bytes());
        self.0.update(b)
    }
    pub fn entry(self, kind: &str) -> Entry {
        let id = format!("{:x}", self.0.finalize());
        Entry(root().join(kind).join(id))
    }
}
impl Default for Key {
    fn default() -> Self {
        Self::new()
    }
}
pub struct Entry(PathBuf);
impl Entry {
    fn checksum(&self, data: &[u8]) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(self.0.file_name().unwrap().as_encoded_bytes());
        h.update(data);
        h.finalize().into()
    }
    pub fn read(&self) -> Option<Vec<u8>> {
        let mut bytes = fs::read(&self.0).ok()?;
        let n = bytes.len().checked_sub(32)?;
        if self.checksum(&bytes[..n]) != bytes[n..] {
            return None;
        }
        bytes.truncate(n);
        Some(bytes)
    }
    pub fn publish(&self, data: &[u8]) {
        // Read-only homes and full disks must not break compilation.
        let write = || -> std::io::Result<()> {
            let dir = self.0.parent().unwrap();
            fs::create_dir_all(dir)?;
            let mut f = tempfile::NamedTempFile::new_in(dir)?;
            f.write_all(data)?;
            f.write_all(&self.checksum(data))?;
            f.persist(&self.0)?;
            Ok(())
        };
        let _ = write();
    }
}
