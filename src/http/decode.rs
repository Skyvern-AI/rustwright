use crate::recording::archive::crc32;
use brotli_decompressor::DecompressorWriter;
use miniz_oxide::inflate::stream::{inflate, InflateState};
use miniz_oxide::{DataFormat, MZError, MZFlush, MZStatus};
use std::io::{self, Write};

enum Coding {
    Identity,
    Brotli(Box<DecompressorWriter<Vec<u8>>>),
    Start(Header),
    Inflate(Box<InflateState>, u32, usize),
    Trailer(Vec<u8>),
    Done,
}

pub(super) struct Decoder {
    name: String,
    coding: Coding,
    output: Vec<u8>,
    pub size: usize,
}

fn bad(name: &str) -> io::Error {
    io::Error::other(format!(
        "failed to decompress '{name}' encoding: invalid compressed data"
    ))
}

impl Decoder {
    pub fn new(name: String) -> Self {
        let coding = match name.as_str() {
            "br" => Coding::Brotli(Box::new(DecompressorWriter::new(Vec::new(), 16384))),
            "gzip" | "x-gzip" | "deflate" => Coding::Start(Header::default()),
            _ => Coding::Identity,
        };
        Self {
            name,
            coding,
            output: vec![],
            size: 0,
        }
    }

    pub fn compressed(&self) -> bool {
        !matches!(self.coding, Coding::Identity)
    }

    pub fn push(&mut self, input: &[u8]) -> io::Result<()> {
        self.size += input.len();
        self.feed(input)
    }

    // Only the two-byte deflate prefix is replayed, after switching to Inflate.
    fn feed(&mut self, mut input: &[u8]) -> io::Result<()> {
        let name = &self.name;
        let gzip = name != "deflate";
        while !input.is_empty() {
            match &mut self.coding {
                Coding::Identity => return self.output.write_all(input),
                Coding::Brotli(writer) => return writer.write_all(input).map_err(|_| bad(name)),
                Coding::Start(head) => {
                    let b = input[0];
                    input = &input[1..];
                    if gzip {
                        if !head.push(b).ok_or_else(|| bad(name))? {
                            continue;
                        }
                        self.coding = Coding::Inflate(
                            InflateState::new_boxed(DataFormat::Raw),
                            !0,
                            self.output.len(),
                        );
                    } else {
                        head.bytes.push(b);
                        if head.bytes.len() < 2 {
                            continue;
                        }
                        let prefix = [head.bytes[0], b];
                        let zlib = prefix[0] & 15 == 8
                            && prefix[0] <= 120
                            && u16::from_be_bytes(prefix) % 31 == 0;
                        let format = if zlib {
                            DataFormat::Zlib
                        } else {
                            DataFormat::Raw
                        };
                        self.coding = Coding::Inflate(InflateState::new_boxed(format), !0, 0);
                        self.feed(&prefix)?;
                        return self.feed(input);
                    }
                }
                Coding::Inflate(state, crc, start) => {
                    let mut buf = [0; 32768];
                    let result = inflate(state, input, &mut buf, MZFlush::None);
                    let status = result.status.map_err(|_| bad(name))?;
                    if result.bytes_consumed + result.bytes_written == 0 {
                        return Err(bad(name));
                    }
                    let bytes = &buf[..result.bytes_written];
                    input = &input[result.bytes_consumed..];
                    self.output.extend_from_slice(bytes);
                    if gzip {
                        *crc = crc32(*crc, bytes);
                    }
                    if status == MZStatus::StreamEnd {
                        self.coding = if gzip {
                            let size = (self.output.len() - *start) as u32;
                            let mut trailer = [(!*crc).to_le_bytes(), size.to_le_bytes()].concat();
                            trailer.reverse();
                            Coding::Trailer(trailer)
                        } else {
                            Coding::Done
                        };
                    }
                }
                Coding::Trailer(bytes) if bytes.is_empty() => {
                    self.coding = if input[0] == 0 {
                        Coding::Done
                    } else {
                        Coding::Start(Header::default())
                    };
                }
                Coding::Trailer(bytes) => {
                    if bytes.pop() != Some(input[0]) {
                        return Err(bad(name));
                    }
                    input = &input[1..];
                }
                Coding::Done if gzip && input.iter().all(|b| *b == 0) => return Ok(()),
                Coding::Done => return Err(bad(name)),
            }
        }
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<Vec<u8>> {
        if self.size == 0 {
            return Ok(vec![]);
        }
        match self.coding {
            // write_all already failed on invalid input. At EOF, NeedsMoreInput
            // returns the bytes emitted so far, just like a Brotli flush.
            Coding::Brotli(w) => Ok(w.into_inner().unwrap_or_else(|partial| partial)),
            Coding::Start(_) if self.name == "deflate" => Err(bad(&self.name)),
            Coding::Inflate(mut state, _, _) => {
                let mut buf = [0; 32768];
                let strict = self.name == "deflate";
                let flush = if strict {
                    MZFlush::Finish
                } else {
                    MZFlush::None
                };
                let result = inflate(&mut state, &[], &mut buf, flush);
                if (strict && result.status != Ok(MZStatus::StreamEnd))
                    || matches!(result.status, Err(MZError::Data))
                {
                    return Err(bad(&self.name));
                }
                self.output.extend_from_slice(&buf[..result.bytes_written]);
                Ok(self.output)
            }
            _ => Ok(self.output),
        }
    }
}

// RFC 1952. Walk optional fields once, even with one byte per network read.
#[derive(Default)]
struct Header {
    bytes: Vec<u8>,
    flags: u8,
    end: usize,
}
impl Header {
    fn push(&mut self, byte: u8) -> Option<bool> {
        self.bytes.push(byte);
        let h = &self.bytes;
        if h.len() > 65536 || (h.len() <= 3 && ![31, 139, 8].starts_with(h)) {
            return None;
        }
        if h.len() < 10 {
            return Some(false);
        }
        if h.len() == 10 {
            if h[3] & 0xe0 != 0 {
                return None;
            }
            self.flags = h[3];
            self.end = 10;
        }
        if self.flags & 4 != 0 {
            if h.len() < 12 {
                return Some(false);
            }
            self.end = 12 + u16::from_le_bytes([h[10], h[11]]) as usize;
            self.flags &= !4;
        }
        if h.len() < self.end {
            return Some(false);
        }
        for flag in [8, 16] {
            if self.flags & flag != 0 {
                if h.len() == self.end || byte != 0 {
                    return Some(false);
                }
                self.flags &= !flag;
                self.end = h.len();
            }
        }
        if self.flags & 2 != 0 {
            if h.len() < self.end + 2 {
                return Some(false);
            }
            let check = (!crc32(!0, &h[..self.end]) as u16).to_le_bytes();
            if h[self.end..] != check {
                return None;
            }
        }
        Some(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fragmented_streams() {
        for (name, bytes) in [
            ("br", &b"\x0b\x01\x80str\x03"[..]),
            (
                "deflate",
                &b"\x78\x9c\x2b\x2e\x29\x02\x00\x02\xb6\x01\x5a"[..],
            ),
            ("deflate", &b"\x2b\x2e\x29\x02\x00"[..]),
            (
                "gzip",
                &b"\x1f\x8b\x08\x00\0\0\0\0\0\xff\x2b\x2e\x29\x02\0\xf9\xa3\xae\x5c\x03\0\0\0"[..],
            ),
        ] {
            let mut d = Decoder::new(name.into());
            for b in bytes {
                d.push(&[*b]).unwrap();
            }
            assert_eq!(d.finish().unwrap(), b"str");
            assert!(Decoder::new(name.into()).finish().unwrap().is_empty());
            let mut cut = Decoder::new(name.into());
            cut.push(&bytes[..bytes.len() - 1]).unwrap();
            if name == "deflate" {
                assert!(cut.finish().is_err());
            } else {
                assert_eq!(cut.finish().unwrap(), b"str");
            }
            if name == "gzip" {
                let mut padded = Decoder::new("x-gzip".into());
                padded.push(bytes).unwrap();
                padded.push(&[0; 4]).unwrap();
                assert_eq!(padded.finish().unwrap(), b"str");
            }
            let mut d = Decoder::new(name.into());
            assert!(d.push(b"Hello, world!").and_then(|_| d.finish()).is_err());
        }
    }
}
