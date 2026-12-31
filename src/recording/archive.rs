use super::files::{blocking, AtomicFile, Sealed};
use std::fs::File;
use std::io::{self, BufWriter, Seek, Write};
use std::path::PathBuf;

const FLAGS: u16 = (1 << 11) | (1 << 3); // UTF-8 names and data descriptors.
const MAX32: u32 = u32::MAX;

const CRC_TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < table.len() {
        let mut value = i as u32;
        let mut bit = 0;
        while bit < 8 {
            value = (value >> 1) ^ (0xedb88320 * (value & 1));
            bit += 1;
        }
        table[i] = value;
        i += 1;
    }
    table
};

pub(crate) fn crc32(crc: u32, bytes: &[u8]) -> u32 {
    bytes.iter().fold(crc, |sum, &byte| {
        CRC_TABLE[(sum as u8 ^ byte) as usize] ^ (sum >> 8)
    })
}

struct Checksum<'a, W> {
    output: &'a mut W,
    crc: u32,
}

impl<W: Write> Write for Checksum<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.output.write(bytes)?;
        self.crc = crc32(self.crc, &bytes[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

fn validate(name: &str) -> io::Result<()> {
    if name.len() > u16::MAX as usize
        || name.contains(['\\', ':', '\0'])
        || name.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid ZIP entry name",
        ));
    }
    Ok(())
}

// ZIP records use little-endian integers without alignment padding.
trait Fields: Write {
    fn u16(&mut self, v: u16) -> io::Result<()> {
        self.write_all(&v.to_le_bytes())
    }
    fn u32(&mut self, v: u32) -> io::Result<()> {
        self.write_all(&v.to_le_bytes())
    }
    fn u64(&mut self, v: u64) -> io::Result<()> {
        self.write_all(&v.to_le_bytes())
    }
}

impl<W: Write> Fields for W {}

struct Header<'a> {
    name: &'a str,
    size: u64,
    offset: u64,
    large_size: bool,
    large_offset: bool,
}

impl Header<'_> {
    fn write(&self, out: &mut impl Write, crc: Option<u32>) -> io::Result<()> {
        let central = crc.is_some();
        let include_offset = central && self.large_offset;
        let extra = 16 * u16::from(self.large_size) + 8 * u16::from(include_offset);
        let version = if self.large_size || self.large_offset {
            45
        } else {
            20
        };
        if central {
            out.u32(0x02014b50)?;
            out.u16(version)?;
        } else {
            out.u32(0x04034b50)?;
        }
        out.u16(version)?;
        out.u16(FLAGS)?;
        out.u16(0)?; // Stored.
        out.u16(0)?;
        out.u16(33)?; // 1980-01-01.
        out.u32(crc.unwrap_or(0))?;
        let size = if self.large_size {
            MAX32
        } else if central {
            self.size as u32
        } else {
            0
        };
        out.u32(size)?;
        out.u32(size)?;
        out.u16(self.name.len() as u16)?;
        out.u16(if extra == 0 { 0 } else { extra + 4 })?;
        if central {
            out.u16(0)?; // Comment length.
            out.u16(0)?; // Disk number.
            out.u16(0)?; // Internal attributes.
            out.u32(0)?; // External attributes.
            out.u32(if include_offset {
                MAX32
            } else {
                self.offset as u32
            })?;
        }
        out.write_all(self.name.as_bytes())?;
        if extra != 0 {
            out.u16(1)?;
            out.u16(extra)?;
            if self.large_size {
                out.u64(self.size)?;
                out.u64(self.size)?;
            }
            if include_offset {
                out.u64(self.offset)?;
            }
        }
        Ok(())
    }

    fn descriptor(&self, out: &mut impl Write, crc: u32) -> io::Result<()> {
        out.u32(0x08074b50)?;
        out.u32(crc)?;
        if self.large_size {
            out.u64(self.size)?;
            out.u64(self.size)
        } else {
            out.u32(self.size as u32)?;
            out.u32(self.size as u32)
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Archive {
    size_limit: u64,
    count_limit: u64,
}

impl Default for Archive {
    fn default() -> Self {
        Self {
            size_limit: MAX32.into(),
            count_limit: u16::MAX.into(),
        }
    }
}

impl Archive {
    pub(crate) async fn publish(
        self,
        path: PathBuf,
        entries: impl IntoIterator<Item = (String, Sealed)> + Send + 'static,
    ) -> io::Result<()> {
        blocking(move || {
            let mut output = AtomicFile::create(path)?;
            self.write(output.file(), entries)?;
            output.publish()
        })
        .await
    }

    fn write(
        self,
        file: &mut File,
        entries: impl IntoIterator<Item = (String, Sealed)>,
    ) -> io::Result<()> {
        let mut out = BufWriter::new(file);
        let mut directory = BufWriter::new(tempfile::tempfile()?);
        let mut count = 0u64;
        let mut zip64 = false;
        for (name, entry) in entries {
            validate(&name)?;
            let offset = out.stream_position()?;
            let header = Header {
                name: &name,
                size: entry.length,
                offset,
                large_size: entry.length >= self.size_limit,
                large_offset: offset >= self.size_limit,
            };
            zip64 |= header.large_size || header.large_offset;
            header.write(&mut out, None)?;
            let mut sink = Checksum {
                output: &mut out,
                crc: MAX32,
            };
            entry.copy_to(&mut sink)?;
            let crc = !sink.crc;
            header.descriptor(&mut out, crc)?;
            header.write(&mut directory, Some(crc))?;
            count += 1;
        }
        let offset = out.stream_position()?;
        directory.flush()?;
        let directory = directory.get_mut();
        directory.rewind()?;
        let size = io::copy(directory, &mut out)?;
        let wide_count = count >= self.count_limit;
        let wide_size = size >= self.size_limit;
        let wide_offset = offset >= self.size_limit;
        if zip64 || wide_count || wide_size || wide_offset {
            out.u32(0x06064b50)?;
            out.u64(44)?;
            out.u16(45)?;
            out.u16(45)?;
            out.u32(0)?;
            out.u32(0)?;
            out.u64(count)?;
            out.u64(count)?;
            out.u64(size)?;
            out.u64(offset)?;
            out.u32(0x07064b50)?;
            out.u32(0)?;
            out.u64(offset + size)?;
            out.u32(1)?;
        }
        let short_count = if wide_count { u16::MAX } else { count as u16 };
        out.u32(0x06054b50)?;
        out.u16(0)?;
        out.u16(0)?;
        out.u16(short_count)?;
        out.u16(short_count)?;
        out.u32(if wide_size { MAX32 } else { size as u32 })?;
        out.u32(if wide_offset { MAX32 } else { offset as u32 })?;
        out.u16(0)?;
        out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::files::Spool;
    use std::fs;

    #[test]
    fn crc32_vector() -> io::Result<()> {
        let mut output = io::sink();
        let mut sink = Checksum {
            output: &mut output,
            crc: MAX32,
        };
        sink.write_all(b"1234")?;
        sink.write_all(b"56789")?;
        assert_eq!(!sink.crc, 0xcbf43926);
        Ok(())
    }

    #[tokio::test]
    async fn stored_entries_and_zip64() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("out.zip");
        let spool = Spool::new().await?;
        let mut entry = spool.entry().await?;
        let empty = entry.seal();
        entry.append(b"123456789".to_vec()).await?;
        let entries = [
            ("empty".to_owned(), empty),
            ("r/é".to_owned(), entry.seal()),
        ];
        entry.append(b"excluded".to_vec()).await?;
        drop(entry);
        drop(spool);
        for wide in [false, true] {
            let archive = if wide {
                Archive {
                    size_limit: 8,
                    count_limit: 1,
                }
            } else {
                Archive::default()
            };
            archive.publish(path.clone(), entries.clone()).await?;
            let bytes = fs::read(&path)?;
            let short = |i: usize| u16::from_le_bytes(bytes[i..i + 2].try_into().unwrap());
            let word = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
            let long = |i: usize| u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
            assert_eq!(word(0), 0x04034b50);
            assert_eq!(word(35), 0x08074b50);
            assert_eq!(word(39), 0);
            assert_eq!(word(51), 0x04034b50);
            assert_eq!(short(57), FLAGS);
            assert_eq!(&bytes[81..85], "r/é".as_bytes());
            let data = if wide { 105 } else { 85 };
            assert_eq!(&bytes[data..data + 9], b"123456789");
            assert_eq!(word(data + 9), 0x08074b50);
            assert_eq!(word(data + 13), 0xcbf43926);
            let end = bytes.len() - 22;
            assert_eq!(word(end), 0x06054b50);
            let central = if wide {
                assert_eq!(short(79), 20);
                assert_eq!(long(89), 9);
                assert_eq!(long(data + 17), 9);
                assert_eq!(long(data + 25), 9);
                assert_eq!(short(end + 10), u16::MAX);
                assert_eq!(word(end + 16), MAX32);
                assert_eq!(word(end - 20), 0x07064b50);
                let record = long(end - 12) as usize;
                assert_eq!(record, end - 76);
                assert_eq!(word(record), 0x06064b50);
                assert_eq!(long(record + 32), 2);
                long(record + 48) as usize
            } else {
                assert_eq!(short(end + 10), 2);
                word(end + 16) as usize
            };
            assert_eq!(word(central), 0x02014b50);
            let second = central + 51;
            assert_eq!(word(second), 0x02014b50);
            assert_eq!(word(second + 16), 0xcbf43926);
            if wide {
                assert_eq!(word(second + 20), MAX32);
                assert_eq!(word(second + 42), MAX32);
                assert_eq!(short(second + 52), 24);
                assert_eq!(long(second + 54), 9);
                assert_eq!(long(second + 70), 51);
            } else {
                assert_eq!(word(second + 20), 9);
                assert_eq!(word(second + 42), 51);
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn failed_publish_cleans_up_and_can_retry() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let destination = dir.path().join("out.zip");
        let spool = Spool::new().await?;
        let mut writer = spool.entry().await?;
        writer.append(b"original".to_vec()).await?;
        let entry = writer.seal();
        for name in ["../x", "a/../x", "/abs", "C:x", "a\\b", "a//b", "a\0b"] {
            let error = Archive::default()
                .publish(destination.clone(), [(name.into(), entry.clone())])
                .await
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(fs::read_dir(dir.path())?.count(), 0);
        }
        fs::create_dir(&destination)?;
        let error = Archive::default()
            .publish(destination.clone(), [("ok".into(), entry.clone())])
            .await
            .unwrap_err();
        assert!(error.raw_os_error().is_some());
        assert!(destination.is_dir());
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        fs::remove_dir(&destination)?;
        entry.publish(destination.clone()).await?;
        writer.append(b" suffix".to_vec()).await?;
        Archive::default()
            .publish(
                destination.clone(),
                [
                    ("ok".into(), writer.seal()),
                    ("../bad".into(), entry.clone()),
                ],
            )
            .await
            .unwrap_err();
        assert_eq!(fs::read(&destination)?, b"original");
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        Archive::default()
            .publish(destination.clone(), [("ok".into(), writer.seal())])
            .await?;
        assert!(fs::read(destination)?.starts_with(b"PK\x03\x04"));
        Ok(())
    }
}
