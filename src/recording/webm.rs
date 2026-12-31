use super::files::{Entry, Sealed};
use std::io;

const EBML: u32 = 0x1a45dfa3;
const EBML_VERSION: u32 = 0x4286;
const EBML_READ_VERSION: u32 = 0x42f7;
const MAX_ID_LENGTH: u32 = 0x42f2;
const MAX_SIZE_LENGTH: u32 = 0x42f3;
const DOC_TYPE: u32 = 0x4282;
const DOC_TYPE_VERSION: u32 = 0x4287;
const DOC_TYPE_READ_VERSION: u32 = 0x4285;
const SEGMENT: u32 = 0x18538067;
const VOID: u32 = 0xec;
const SEEK_HEAD: u32 = 0x114d9b74;
const SEEK: u32 = 0x4dbb;
const SEEK_ID: u32 = 0x53ab;
const SEEK_POSITION: u32 = 0x53ac;
const INFO: u32 = 0x1549a966;
const TIMESTAMP_SCALE: u32 = 0x2ad7b1;
const MUXING_APP: u32 = 0x4d80;
const WRITING_APP: u32 = 0x5741;
const DURATION: u32 = 0x4489;
const TRACKS: u32 = 0x1654ae6b;
const TRACK_ENTRY: u32 = 0xae;
const TRACK_NUMBER: u32 = 0xd7;
const TRACK_UID: u32 = 0x73c5;
const TRACK_TYPE: u32 = 0x83;
const FLAG_LACING: u32 = 0x9c;
const CODEC_ID: u32 = 0x86;
const DEFAULT_DURATION: u32 = 0x23e383;
const VIDEO: u32 = 0xe0;
const PIXEL_WIDTH: u32 = 0xb0;
const PIXEL_HEIGHT: u32 = 0xba;
const CLUSTER: u32 = 0x1f43b675;
const TIMESTAMP: u32 = 0xe7;
const SIMPLE_BLOCK: u32 = 0xa3;
const CUES: u32 = 0x1c53bb6b;
const CUE_POINT: u32 = 0xbb;
const CUE_TIME: u32 = 0xb3;
const CUE_TRACK_POSITIONS: u32 = 0xb7;
const CUE_TRACK: u32 = 0xf7;
const CUE_CLUSTER_POSITION: u32 = 0xf1;

const UNKNOWN: u64 = (1 << 56) - 1;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn minimal(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|&b| b != 0)
        .unwrap_or(bytes.len() - 1);
    &bytes[start..]
}

fn prefix(out: &mut Vec<u8>, id: u32, size: u64) {
    out.extend_from_slice(minimal(&id.to_be_bytes()));
    // A size with all data bits set means unknown, so reserve that value.
    let width = (64 - (size + 1).leading_zeros()).div_ceil(7);
    out.extend_from_slice(minimal(&(size | (1 << (7 * width))).to_be_bytes()));
}

fn field(out: &mut Vec<u8>, id: u32, bytes: &[u8]) {
    prefix(out, id, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn uint(out: &mut Vec<u8>, id: u32, value: u64) {
    field(out, id, minimal(&value.to_be_bytes()));
}

// Each metadata group below fits in a one-byte size field.
fn group(out: &mut Vec<u8>, id: u32, children: impl FnOnce(&mut Vec<u8>)) {
    prefix(out, id, 0);
    let start = out.len();
    children(out);
    let len = out.len() - start;
    assert!(len < 127);
    out[start - 1] = 0x80 | len as u8;
}

fn begin(out: &mut Vec<u8>, id: u32) {
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&((1 << 56) | UNKNOWN).to_be_bytes());
}

async fn close(file: &mut Entry, data_start: u64) -> io::Result<()> {
    let size = file.seal().length - data_start;
    if size >= UNKNOWN {
        return Err(invalid("WebM element exceeds the 56-bit size limit"));
    }
    let bytes = ((1 << 56) | size).to_be_bytes();
    file.overwrite(data_start - 8, bytes.to_vec()).await
}

fn seek_head(positions: [u64; 3]) -> Vec<u8> {
    let mut bytes = Vec::new();
    group(&mut bytes, SEEK_HEAD, |out| {
        for (id, position) in [INFO, TRACKS, CUES].into_iter().zip(positions) {
            group(out, SEEK, |out| {
                field(out, SEEK_ID, &id.to_be_bytes());
                field(out, SEEK_POSITION, &position.to_be_bytes());
            });
        }
    });
    bytes
}

fn cue(out: &mut Vec<u8>, time: u64, position: u64) {
    group(out, CUE_POINT, |out| {
        field(out, CUE_TIME, &time.to_be_bytes());
        group(out, CUE_TRACK_POSITIONS, |out| {
            uint(out, CUE_TRACK, 1);
            field(out, CUE_CLUSTER_POSITION, &position.to_be_bytes());
        });
    });
}

fn milliseconds(us: u64) -> u64 {
    us / 1000 + u64::from(us % 1000 >= 500)
}

pub(crate) enum Codec {
    Vp9,
    Vp8,
}

pub(crate) struct Writer {
    file: Entry,
    // Seek and cue positions count from the Segment payload. Patches use file offsets.
    segment_start: u64,
    info: u64,
    duration: u64,
    tracks: u64,
    cluster_start: u64,
    cluster_ms: u64,
    last_us: Option<u64>,
    cues: Vec<(u64, u64)>,
    failure: Option<io::Error>,
}

impl Writer {
    pub(crate) async fn open(
        mut file: Entry,
        codec: Codec,
        width: u32,
        height: u32,
        fps: f64,
    ) -> io::Result<Self> {
        if file.seal().length != 0 {
            return Err(invalid("WebM needs an empty spool entry"));
        }
        if width == 0 || height == 0 {
            return Err(invalid("WebM dimensions must be positive"));
        }
        let frame_ns = (1_000_000_000.0 / fps).round();
        if !(1.0..u64::MAX as f64).contains(&frame_ns) {
            return Err(invalid("Invalid WebM frame rate"));
        }
        let mut header = Vec::new();
        group(&mut header, EBML, |out| {
            uint(out, EBML_VERSION, 1);
            uint(out, EBML_READ_VERSION, 1);
            uint(out, MAX_ID_LENGTH, 4);
            uint(out, MAX_SIZE_LENGTH, 8);
            field(out, DOC_TYPE, b"webm");
            uint(out, DOC_TYPE_VERSION, 4);
            uint(out, DOC_TYPE_READ_VERSION, 2);
        });
        begin(&mut header, SEGMENT);
        let segment_start = header.len() as u64;
        // Fixed-width seek positions keep the final SeekHead the size of this Void.
        let reserve = seek_head([0; 3]).len();
        field(&mut header, VOID, &vec![0; reserve - 2]);
        let info = header.len() as u64 - segment_start;
        group(&mut header, INFO, |out| {
            uint(out, TIMESTAMP_SCALE, 1_000_000);
            field(out, MUXING_APP, b"Rustwright");
            field(out, WRITING_APP, b"Rustwright");
            field(out, DURATION, &0f64.to_be_bytes());
        });
        let duration = header.len() as u64 - 8;
        let tracks = header.len() as u64 - segment_start;
        group(&mut header, TRACKS, |out| {
            group(out, TRACK_ENTRY, |out| {
                uint(out, TRACK_NUMBER, 1);
                uint(out, TRACK_UID, 1);
                uint(out, TRACK_TYPE, 1);
                uint(out, FLAG_LACING, 0);
                let id = match codec {
                    Codec::Vp9 => b"V_VP9",
                    Codec::Vp8 => b"V_VP8",
                };
                field(out, CODEC_ID, id);
                uint(out, DEFAULT_DURATION, frame_ns as u64);
                group(out, VIDEO, |out| {
                    uint(out, PIXEL_WIDTH, width.into());
                    uint(out, PIXEL_HEIGHT, height.into());
                });
            });
        });
        file.append(header).await?;
        Ok(Self {
            file,
            segment_start,
            info,
            duration,
            tracks,
            cluster_start: 0,
            cluster_ms: 0,
            last_us: None,
            cues: Vec::new(),
            failure: None,
        })
    }

    pub(crate) async fn packet(&mut self, us: u64, key: bool, bytes: &[u8]) -> io::Result<()> {
        if let Some(error) = &self.failure {
            return Err(copy_error(error));
        }
        // Cancellation can leave a blocking write in flight. Never seal that file.
        self.failure = Some(io::ErrorKind::Interrupted.into());
        let result = self.write_packet(us, key, bytes).await;
        self.failure = result.as_ref().err().map(copy_error);
        result
    }

    async fn write_packet(&mut self, us: u64, key: bool, bytes: &[u8]) -> io::Result<()> {
        let ms = milliseconds(us);
        if let Some(last) = self.last_us {
            let previous = milliseconds(last);
            if ms <= previous {
                return Err(invalid(format!(
                    "WebM timestamp {us} us ({ms} ms) must follow {last} us ({previous} ms)"
                )));
            }
        } else if !key {
            return Err(invalid("The first WebM packet must be a key frame"));
        }
        let size = bytes.len() as u64 + 4;
        if bytes.is_empty() || size >= UNKNOWN {
            return Err(invalid("Invalid WebM packet size"));
        }
        let mut out = Vec::with_capacity(bytes.len() + 40);
        if key || ms - self.cluster_ms > i16::MAX as u64 {
            if self.last_us.is_some() {
                close(&mut self.file, self.cluster_start).await?;
            }
            let position = self.file.seal().length;
            if key {
                self.cues.push((ms, position - self.segment_start));
            }
            begin(&mut out, CLUSTER);
            self.cluster_start = position + out.len() as u64;
            self.cluster_ms = ms;
            uint(&mut out, TIMESTAMP, ms);
        }
        prefix(&mut out, SIMPLE_BLOCK, size);
        out.push(0x81); // Track 1 as an EBML variable-length integer.
        out.extend_from_slice(&((ms - self.cluster_ms) as i16).to_be_bytes());
        out.push(if key { 0x80 } else { 0 });
        out.extend_from_slice(bytes);
        self.file.append(out).await?;
        self.last_us = Some(us);
        Ok(())
    }

    pub(crate) async fn finish(mut self, duration_us: u64) -> io::Result<Sealed> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        let last = self.last_us.ok_or_else(|| invalid("No WebM packets"))?;
        if duration_us <= last {
            return Err(invalid("WebM duration must extend past the last packet"));
        }
        close(&mut self.file, self.cluster_start).await?;
        let cues = self.file.seal().length - self.segment_start;
        // Both integers in a cue have fixed widths. Stream the index in batches.
        let mut out = Vec::new();
        cue(&mut out, 0, 0);
        let size = out.len() as u64 * self.cues.len() as u64;
        if size >= UNKNOWN {
            return Err(invalid("WebM cues exceed the 56-bit size limit"));
        }
        out.clear();
        prefix(&mut out, CUES, size);
        for (time, position) in self.cues {
            cue(&mut out, time, position);
            if out.len() >= 16 * 1024 {
                self.file.append(std::mem::take(&mut out)).await?;
            }
        }
        if !out.is_empty() {
            self.file.append(out).await?;
        }
        let duration = (duration_us as f64 / 1000.0).to_be_bytes();
        self.file
            .overwrite(self.duration, duration.to_vec())
            .await?;
        let seek = seek_head([self.info, self.tracks, cues]);
        self.file.overwrite(self.segment_start, seek).await?;
        close(&mut self.file, self.segment_start).await?;
        Ok(self.file.seal())
    }
}

fn copy_error(error: &io::Error) -> io::Error {
    match error.raw_os_error() {
        Some(code) => io::Error::from_raw_os_error(code),
        None => io::Error::new(error.kind(), error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::files::Spool;

    struct Element<'a> {
        start: usize,
        size_width: usize,
        unknown: bool,
        data: &'a [u8],
    }

    fn number(bytes: &[u8]) -> u64 {
        assert!((1..=8).contains(&bytes.len()));
        bytes.iter().fold(0, |n, &b| (n << 8) | u64::from(b))
    }

    // Read siblings up to the parent boundary. Unknown sizes extend to EOF.
    fn read<const N: usize>(bytes: &[u8], ids: [u32; N]) -> [Element<'_>; N] {
        let mut pos = 0usize;
        let elements = ids.map(|id| {
            let start = pos;
            let id_width = bytes[pos].leading_zeros() as usize + 1;
            assert_eq!(number(&bytes[pos..pos + id_width]), u64::from(id));
            pos += id_width;
            let size_width = bytes[pos].leading_zeros() as usize + 1;
            let mask = (1u64 << (7 * size_width)) - 1;
            let size = number(&bytes[pos..pos + size_width]) & mask;
            pos += size_width;
            let unknown = size == mask;
            let end = if unknown {
                assert!(matches!(id, SEGMENT | CLUSTER));
                bytes.len()
            } else {
                pos + size as usize
            };
            let data = &bytes[pos..end];
            pos = end;
            Element {
                start,
                size_width,
                unknown,
                data,
            }
        });
        assert_eq!(pos, bytes.len());
        elements
    }

    fn block(element: &Element<'_>, delta: i16, key: bool, payload: &[u8]) {
        assert!(!element.unknown);
        assert_eq!(element.data[0], 0x81);
        assert_eq!(&element.data[1..3], &delta.to_be_bytes());
        assert_eq!(element.data[3], if key { 0x80 } else { 0 });
        assert_eq!(&element.data[4..], payload);
    }

    fn check_track(tracks: &Element<'_>, id: &[u8], ns: u64, dimensions: (u64, u64)) {
        let [track] = read(tracks.data, [TRACK_ENTRY]);
        let [num, uid, kind, lace, codec, frame, video] = read(
            track.data,
            [
                TRACK_NUMBER,
                TRACK_UID,
                TRACK_TYPE,
                FLAG_LACING,
                CODEC_ID,
                DEFAULT_DURATION,
                VIDEO,
            ],
        );
        assert_eq!(number(num.data), 1);
        assert_ne!(number(uid.data), 0);
        assert_eq!(number(kind.data), 1);
        assert_eq!(number(lace.data), 0);
        assert_eq!(codec.data, id);
        assert_eq!(number(frame.data), ns);
        let [width, height] = read(video.data, [PIXEL_WIDTH, PIXEL_HEIGHT]);
        assert_eq!((number(width.data), number(height.data)), dimensions);
    }

    #[tokio::test]
    async fn finished_timeline_and_indexes() -> io::Result<()> {
        let spool = Spool::new().await?;
        let mut writer = Writer::open(spool.entry().await?, Codec::Vp9, 800, 450, 29.97).await?;
        writer.packet(0, true, &[7; 123]).await?;
        writer.packet(33_367, false, b"a").await?;
        writer.packet(66_734, false, b"b").await?;
        writer.packet(32_767_499, false, b"c").await?;
        writer.packet(32_767_500, false, b"d").await?;
        writer.packet(33_000_500, false, b"e").await?;
        writer.packet(34_000_000, true, b"f").await?;
        let mut bytes = Vec::new();
        writer.finish(34_033_367).await?.copy_to(&mut bytes)?;

        let [header, segment] = read(&bytes, [EBML, SEGMENT]);
        let [_, _, _, _, doc, _, _] = read(
            header.data,
            [
                EBML_VERSION,
                EBML_READ_VERSION,
                MAX_ID_LENGTH,
                MAX_SIZE_LENGTH,
                DOC_TYPE,
                DOC_TYPE_VERSION,
                DOC_TYPE_READ_VERSION,
            ],
        );
        assert_eq!(doc.data, b"webm");
        assert_eq!(segment.size_width, 8);
        assert!(!segment.unknown);
        let [head, info, tracks, first, second, third, cues] = read(
            segment.data,
            [SEEK_HEAD, INFO, TRACKS, CLUSTER, CLUSTER, CLUSTER, CUES],
        );
        for cluster in [&first, &second, &third] {
            assert!(!cluster.unknown);
            assert_eq!(cluster.size_width, 8);
        }
        let [scale, mux, app, duration] = read(
            info.data,
            [TIMESTAMP_SCALE, MUXING_APP, WRITING_APP, DURATION],
        );
        assert_eq!(number(scale.data), 1_000_000);
        assert_eq!(mux.data, b"Rustwright");
        assert_eq!(app.data, b"Rustwright");
        assert_eq!(f64::from_bits(number(duration.data)), 34_033.367);
        check_track(&tracks, b"V_VP9", 33_366_700, (800, 450));

        let [time, key, a, b, c] = read(
            first.data,
            [
                TIMESTAMP,
                SIMPLE_BLOCK,
                SIMPLE_BLOCK,
                SIMPLE_BLOCK,
                SIMPLE_BLOCK,
            ],
        );
        assert_eq!(number(time.data), 0);
        assert_eq!(key.size_width, 2);
        block(&key, 0, true, &[7; 123]);
        block(&a, 33, false, b"a");
        block(&b, 67, false, b"b");
        block(&c, 32_767, false, b"c");
        let [time, d, e] = read(second.data, [TIMESTAMP, SIMPLE_BLOCK, SIMPLE_BLOCK]);
        assert_eq!(number(time.data), 32_768);
        block(&d, 0, false, b"d");
        block(&e, 233, false, b"e");
        let [time, f] = read(third.data, [TIMESTAMP, SIMPLE_BLOCK]);
        assert_eq!(number(time.data), 34_000);
        block(&f, 0, true, b"f");

        let seeks = read(head.data, [SEEK; 3]);
        let targets = [(INFO, &info), (TRACKS, &tracks), (CUES, &cues)];
        for (seek, (id, target)) in seeks.iter().zip(targets) {
            let [name, position] = read(seek.data, [SEEK_ID, SEEK_POSITION]);
            assert_eq!(name.data, &id.to_be_bytes());
            assert_eq!(number(position.data), target.start as u64);
        }
        let points = read(cues.data, [CUE_POINT; 2]);
        for (point, (ms, target)) in points.iter().zip([(0, &first), (34_000, &third)]) {
            let [time, positions] = read(point.data, [CUE_TIME, CUE_TRACK_POSITIONS]);
            let [track, pos] = read(positions.data, [CUE_TRACK, CUE_CLUSTER_POSITION]);
            assert_eq!(number(time.data), ms);
            assert_eq!(number(track.data), 1);
            assert_eq!(number(pos.data), target.start as u64);
        }
        Ok(())
    }

    #[tokio::test]
    async fn unfinished_stream_keeps_open_sizes() -> io::Result<()> {
        let spool = Spool::new().await?;
        for (fps, ns) in [(25.0, 40_000_000), (30.0, 33_333_333), (60.0, 16_666_667)] {
            let mut writer = Writer::open(spool.entry().await?, Codec::Vp8, 320, 240, fps).await?;
            writer.packet(0, true, b"a").await?;
            writer.packet(40_000, true, b"b").await?;
            let prefix = writer.file.seal();
            drop(writer);
            let mut bytes = Vec::new();
            prefix.copy_to(&mut bytes)?;
            let [_, segment] = read(&bytes, [EBML, SEGMENT]);
            let [_, _, tracks, first, last] =
                read(segment.data, [VOID, INFO, TRACKS, CLUSTER, CLUSTER]);
            check_track(&tracks, b"V_VP8", ns, (320, 240));
            assert!(!first.unknown);
            for open in [&segment, &last] {
                assert_eq!(open.size_width, 8);
                assert!(open.unknown);
            }
            let [time, packet] = read(last.data, [TIMESTAMP, SIMPLE_BLOCK]);
            assert_eq!(number(time.data), 40);
            block(&packet, 0, true, b"b");
        }

        for (us, key) in [(0, false), (40_499, true), (39_000, true)] {
            let mut writer = Writer::open(spool.entry().await?, Codec::Vp8, 320, 240, 25.0).await?;
            if key {
                writer.packet(40_000, true, b"a").await?;
            }
            let error = writer.packet(us, false, b"b").await.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            if key {
                assert!(error.to_string().contains("40000 us"));
                assert!(error.to_string().contains(&format!("{us} us")));
            }
            assert!(writer.finish(80_000).await.is_err());
        }
        Ok(())
    }
}
