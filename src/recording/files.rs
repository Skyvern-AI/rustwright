use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::{NamedTempFile, TempDir, TempPath};
use tokio::sync::Mutex;

pub(super) async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(job)
        .await
        .map_err(io::Error::other)?
}

pub(super) struct AtomicFile {
    temp: NamedTempFile,
    destination: PathBuf,
}

impl AtomicFile {
    pub(super) fn create(destination: PathBuf) -> io::Result<Self> {
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        Ok(Self {
            temp: NamedTempFile::new_in(parent)?,
            destination,
        })
    }

    pub(super) fn file(&mut self) -> &mut File {
        self.temp.as_file_mut()
    }

    pub(super) fn publish(self) -> io::Result<()> {
        self.temp.as_file().sync_all()?;
        self.temp.persist(self.destination).map_err(|e| e.error)?;
        Ok(())
    }
}

pub(crate) struct Spool(Arc<TempDir>);

struct Source {
    path: TempPath,
    _directory: Arc<TempDir>,
}

pub(crate) struct Entry {
    writer: Arc<Mutex<File>>,
    source: Arc<Source>,
    length: u64,
}

#[derive(Clone)]
pub(crate) struct Sealed {
    source: Arc<Source>,
    pub(crate) length: u64,
}

impl Spool {
    pub(crate) async fn new() -> io::Result<Self> {
        blocking(|| {
            let dir = tempfile::tempdir()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))?;
            }
            Ok(Self(Arc::new(dir)))
        })
        .await
    }

    pub(crate) async fn entry(&self) -> io::Result<Entry> {
        let directory = self.0.clone();
        blocking(move || {
            let (file, path) = NamedTempFile::new_in(directory.path())?.into_parts();
            Ok(Entry {
                writer: Arc::new(Mutex::new(file)),
                source: Arc::new(Source {
                    path,
                    _directory: directory,
                }),
                length: 0,
            })
        })
        .await
    }
}

impl Entry {
    pub(crate) async fn append(&mut self, bytes: Vec<u8>) -> io::Result<()> {
        // A cancelled append can still be writing on the blocking pool. Only
        // advance the committed prefix when the caller sees a successful write.
        let mut file = self.writer.clone().lock_owned().await;
        let length = self.length;
        self.length = blocking(move || {
            file.seek(SeekFrom::Start(length))?;
            file.write_all(&bytes)?;
            Ok(length + bytes.len() as u64)
        })
        .await?;
        Ok(())
    }

    pub(crate) async fn append_files(
        &mut self,
        parts: Vec<Sealed>,
        separator: u8,
    ) -> io::Result<()> {
        let mut file = self.writer.clone().lock_owned().await;
        let start = self.length;
        self.length = blocking(move || {
            file.seek(SeekFrom::Start(start))?;
            for (i, part) in parts.into_iter().enumerate() {
                if i != 0 {
                    file.write_all(&[separator])?;
                }
                part.copy_to(&mut *file)?;
            }
            file.stream_position()
        })
        .await?;
        Ok(())
    }

    // Patch a reserved field before handing out the first seal.
    pub(super) async fn overwrite(&mut self, offset: u64, bytes: Vec<u8>) -> io::Result<()> {
        if offset > self.length || bytes.len() as u64 > self.length - offset {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut file = self.writer.clone().lock_owned().await;
        blocking(move || {
            file.seek(SeekFrom::Start(offset))?;
            file.write_all(&bytes)
        })
        .await
    }

    pub(crate) fn seal(&self) -> Sealed {
        Sealed {
            source: self.source.clone(),
            length: self.length,
        }
    }
}

impl Sealed {
    fn reader(&self) -> io::Result<io::Take<File>> {
        Ok(File::open(&self.source.path)?.take(self.length))
    }

    pub(super) fn copy_to(&self, output: &mut impl Write) -> io::Result<()> {
        let count = io::copy(&mut self.reader()?, output)?;
        if count != self.length {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        Ok(())
    }

    pub(crate) async fn bytes(&self) -> io::Result<Vec<u8>> {
        let source = self.clone();
        blocking(move || {
            let mut bytes = Vec::with_capacity(source.length as usize);
            source.copy_to(&mut bytes)?;
            Ok(bytes)
        })
        .await
    }

    pub(crate) async fn publish(&self, path: PathBuf) -> io::Result<()> {
        let source = self.clone();
        blocking(move || {
            let mut output = AtomicFile::create(path)?;
            source.copy_to(output.file())?;
            output.publish()
        })
        .await
    }

    pub(crate) async fn sha1(&self) -> io::Result<String> {
        let source = self.clone();
        blocking(move || digest(BufReader::new(source.reader()?), source.length)).await
    }
}

// Trace and HAR resource names use the lowercase SHA-1 of the content.
pub(crate) fn sha1(bytes: &[u8]) -> String {
    digest(bytes, bytes.len() as u64).expect("slice has its declared length")
}

fn digest(mut input: impl Read, length: u64) -> io::Result<String> {
    let mut state = [
        0x67452301u32,
        0xefcdab89,
        0x98badcfe,
        0x10325476,
        0xc3d2e1f0,
    ];
    let mut block = [0u8; 64];
    for _ in 0..length / 64 {
        input.read_exact(&mut block)?;
        compress(&mut state, &block);
    }
    let tail = (length % 64) as usize;
    input.read_exact(&mut block[..tail])?;
    block[tail] = 0x80;
    block[tail + 1..].fill(0);
    if tail >= 56 {
        compress(&mut state, &block);
        block.fill(0);
    }
    block[56..].copy_from_slice(&length.wrapping_mul(8).to_be_bytes());
    compress(&mut state, &block);
    Ok(state.iter().map(|word| format!("{word:08x}")).collect())
}

fn compress(state: &mut [u32; 5], block: &[u8; 64]) {
    let mut words = [0u32; 80];
    for (word, bytes) in words.iter_mut().zip(block.chunks_exact(4)) {
        *word = u32::from_be_bytes(bytes.try_into().unwrap());
    }
    for i in 16..80 {
        words[i] = (words[i - 3] ^ words[i - 8] ^ words[i - 14] ^ words[i - 16]).rotate_left(1);
    }
    let [mut a, mut b, mut c, mut d, mut e] = *state;
    for (i, word) in words.into_iter().enumerate() {
        let (f, k) = match i {
            0..=19 => ((b & c) | (!b & d), 0x5a827999),
            20..=39 => (b ^ c ^ d, 0x6ed9eba1),
            40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
            _ => (b ^ c ^ d, 0xca62c1d6),
        };
        let next = a
            .rotate_left(5)
            .wrapping_add(f)
            .wrapping_add(e)
            .wrapping_add(k)
            .wrapping_add(word);
        [a, b, c, d, e] = [next, a, b.rotate_left(30), c, d];
    }
    for (slot, word) in state.iter_mut().zip([a, b, c, d, e]) {
        *slot = slot.wrapping_add(word);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sha1_vectors_and_sealed_prefix() -> io::Result<()> {
        let spool = Spool::new().await?;
        let mut entry = spool.entry().await?;
        for (message, expected) in [
            (b"abc".to_vec(), "a9993e364706816aba3e25717850c26c9cd0d89d"),
            (
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq".to_vec(),
                "84983e441c3bd26ebaae4aa1f95129e5e54670f1",
            ),
            (
                vec![b'a'; 1_000_000],
                "34aa973cd4c4daa4f61eeb2bdbad27316534016f",
            ),
        ] {
            assert_eq!(sha1(&message), expected);
            let mut file = spool.entry().await?;
            file.append(message).await?;
            assert_eq!(file.seal().sha1().await?, expected);
        }
        let empty = entry.seal();
        entry.append(b"later".to_vec()).await?;
        let mut rows = spool.entry().await?;
        rows.append(b"[".to_vec()).await?;
        rows.append_files(vec![entry.seal(), empty.clone(), entry.seal()], b',')
            .await?;
        rows.append(b"]".to_vec()).await?;
        assert_eq!(rows.seal().bytes().await?, b"[later,,later]");
        assert_eq!(
            empty.sha1().await?,
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
        Ok(())
    }
}
