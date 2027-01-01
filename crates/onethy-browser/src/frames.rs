use crate::{BrowserError, BrowserResult};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use std::collections::BTreeMap;
use std::sync::Mutex;

pub const FRAME_MAGIC: [u8; 4] = *b"OBF1";
pub const FRAME_PROTOCOL_VERSION: u8 = 1;
pub const FRAME_HEADER_BYTES: usize = 32;
pub const MAX_FRAME_DIM: u32 = 8192;
pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_BUFFERED_TABS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PixelFormat {
    Rgba8 = 1,
    Png = 2,
    Bgra8 = 3,
}

impl PixelFormat {
    pub fn from_u8(v: u8) -> BrowserResult<Self> {
        match v {
            1 => Ok(Self::Rgba8),
            2 => Ok(Self::Png),
            3 => Ok(Self::Bgra8),
            other => Err(BrowserError::Protocol(format!(
                "unsupported frame pixel format: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameHeader {
    pub version: u8,
    pub format: PixelFormat,
    pub tab_id: u64,
    pub sequence: u64,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct BrowserFrame {
    pub tab_id: u64,
    pub sequence: u64,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub data: Vec<u8>,
}

impl BrowserFrame {
    /// Decode a CEF `cpu_frame` base64-encoded premultiplied BGRA buffer into straight RGBA8.
    pub fn from_cef_bgra_b64(
        tab_id: u64,
        sequence: u64,
        width: u32,
        height: u32,
        bgra_b64: &str,
    ) -> BrowserResult<Self> {
        if width == 0 || height == 0 || width > MAX_FRAME_DIM || height > MAX_FRAME_DIM {
            return Err(BrowserError::Protocol(format!(
                "invalid frame dimensions {width}x{height}"
            )));
        }
        let expected_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|v| v.checked_mul(4))
            .ok_or_else(|| BrowserError::Protocol("frame byte size overflow".into()))?;
        if expected_len > MAX_FRAME_BYTES {
            return Err(BrowserError::Protocol(format!(
                "frame exceeds max size ({expected_len} bytes)"
            )));
        }
        let expected_b64 = expected_len.div_ceil(3) * 4;
        if bgra_b64.len() != expected_b64 {
            return Err(BrowserError::Protocol(format!(
                "unexpected bgra_b64 length: got {}, expected {expected_b64}",
                bgra_b64.len()
            )));
        }
        let mut rgba = STANDARD
            .decode(bgra_b64)
            .map_err(|e| BrowserError::Protocol(format!("invalid base64 frame: {e}")))?;
        if rgba.len() != expected_len {
            return Err(BrowserError::Protocol(format!(
                "decoded frame size mismatch: got {}, expected {expected_len}",
                rgba.len()
            )));
        }
        bgra_premul_to_rgba_in_place(&mut rgba);
        Ok(Self {
            tab_id,
            sequence,
            width,
            height,
            format: PixelFormat::Rgba8,
            data: rgba,
        })
    }

    /// Zero-swizzle fast path: base64-decodes CEF `cpu_frame` straight into `PixelFormat::Bgra8`
    /// so the GPU WebGL shader swaps B<->R in <0.2ms without a 1M-pixel CPU loop per frame.
    pub fn from_cef_bgra_b64_fast(
        tab_id: u64,
        sequence: u64,
        width: u32,
        height: u32,
        bgra_b64: &str,
    ) -> BrowserResult<Self> {
        if width == 0 || height == 0 || width > MAX_FRAME_DIM || height > MAX_FRAME_DIM {
            return Err(BrowserError::Protocol(format!(
                "invalid frame dimensions {width}x{height}"
            )));
        }
        let expected_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|v| v.checked_mul(4))
            .ok_or_else(|| BrowserError::Protocol("frame byte size overflow".into()))?;
        if expected_len > MAX_FRAME_BYTES {
            return Err(BrowserError::Protocol(format!(
                "frame exceeds max size ({expected_len} bytes)"
            )));
        }
        let expected_b64 = expected_len.div_ceil(3) * 4;
        if bgra_b64.len() != expected_b64 {
            return Err(BrowserError::Protocol(format!(
                "unexpected bgra_b64 length: got {}, expected {expected_b64}",
                bgra_b64.len()
            )));
        }
        let bgra = STANDARD
            .decode(bgra_b64)
            .map_err(|e| BrowserError::Protocol(format!("invalid base64 frame: {e}")))?;
        if bgra.len() != expected_len {
            return Err(BrowserError::Protocol(format!(
                "decoded frame size mismatch: got {}, expected {expected_len}",
                bgra.len()
            )));
        }
        Ok(Self {
            tab_id,
            sequence,
            width,
            height,
            format: PixelFormat::Bgra8,
            data: bgra,
        })
    }

    pub fn to_png(&self) -> BrowserResult<Vec<u8>> {
        if self.format == PixelFormat::Png {
            return Ok(self.data.clone());
        }
        let rgba_owned;
        let rgba_slice: &[u8] = if self.format == PixelFormat::Bgra8 {
            let mut copy = self.data.clone();
            bgra_premul_to_rgba_in_place(&mut copy);
            rgba_owned = copy;
            &rgba_owned
        } else {
            &self.data
        };
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder
                .write_header()
                .map_err(|e| BrowserError::Protocol(format!("png header error: {e}")))?;
            writer
                .write_image_data(rgba_slice)
                .map_err(|e| BrowserError::Protocol(format!("png encode error: {e}")))?;
        }
        Ok(out)
    }
}

/// Converts premultiplied BGRA pixels into straight RGBA in-place (fast path for opaque pixels).
pub fn bgra_premul_to_rgba_in_place(buf: &mut [u8]) {
    for px in buf.as_chunks_mut::<4>().0 {
        let a = px[3];
        px.swap(0, 2);
        if a == 255 {
            continue;
        }
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else {
            let alpha = u32::from(a);
            px[0] = ((u32::from(px[0]) * 255 + alpha / 2) / alpha).min(255) as u8;
            px[1] = ((u32::from(px[1]) * 255 + alpha / 2) / alpha).min(255) as u8;
            px[2] = ((u32::from(px[2]) * 255 + alpha / 2) / alpha).min(255) as u8;
        }
    }
}

/// Encode a `BrowserFrame` into the versioned binary WebSocket wire format (`OBF1`).
/// Layout (32 bytes header + payload):
/// - [0..4]   magic `OBF1`
/// - [4]      version (`1`)
/// - [5]      format (`1` = RGBA8, `2` = PNG)
/// - [6..8]   reserved (`0`)
/// - [8..16]  tab_id (u64 LE)
/// - [16..24] sequence (u64 LE)
/// - [24..28] width (u32 LE)
/// - [28..32] height (u32 LE)
/// - [32..]   payload bytes
pub fn encode_binary_frame(frame: &BrowserFrame) -> Vec<u8> {
    let mut buf = Vec::with_capacity(FRAME_HEADER_BYTES + frame.data.len());
    buf.extend_from_slice(&FRAME_MAGIC);
    buf.push(FRAME_PROTOCOL_VERSION);
    buf.push(frame.format as u8);
    buf.extend_from_slice(&[0u8, 0u8]);
    buf.extend_from_slice(&frame.tab_id.to_le_bytes());
    buf.extend_from_slice(&frame.sequence.to_le_bytes());
    buf.extend_from_slice(&frame.width.to_le_bytes());
    buf.extend_from_slice(&frame.height.to_le_bytes());
    buf.extend_from_slice(&frame.data);
    buf
}

pub fn decode_binary_frame(bytes: &[u8]) -> BrowserResult<(FrameHeader, &[u8])> {
    if bytes.len() < FRAME_HEADER_BYTES {
        return Err(BrowserError::Protocol(
            "binary frame shorter than 32-byte header".into(),
        ));
    }
    if bytes[0..4] != FRAME_MAGIC {
        return Err(BrowserError::Protocol("invalid binary frame magic".into()));
    }
    let version = bytes[4];
    if version != FRAME_PROTOCOL_VERSION {
        return Err(BrowserError::Protocol(format!(
            "unsupported binary frame protocol version: {version}"
        )));
    }
    let format = PixelFormat::from_u8(bytes[5])?;
    let tab_id = u64::from_le_bytes(bytes[8..16].try_into().expect("slice len"));
    let sequence = u64::from_le_bytes(bytes[16..24].try_into().expect("slice len"));
    let width = u32::from_le_bytes(bytes[24..28].try_into().expect("slice len"));
    let height = u32::from_le_bytes(bytes[28..32].try_into().expect("slice len"));
    let payload = &bytes[FRAME_HEADER_BYTES..];
    if matches!(format, PixelFormat::Rgba8 | PixelFormat::Bgra8) {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|v| v.checked_mul(4))
            .ok_or_else(|| BrowserError::Protocol("frame size overflow".into()))?;
        if payload.len() != expected {
            return Err(BrowserError::Protocol(format!(
                "pixel payload mismatch: got {}, expected {expected}",
                payload.len()
            )));
        }
    }
    Ok((
        FrameHeader {
            version,
            format,
            tab_id,
            sequence,
            width,
            height,
        },
        payload,
    ))
}

/// Bounded coalescing frame buffer keeping at most one latest frame per tab (capped at `MAX_BUFFERED_TABS`).
/// Prevents unbounded memory growth when a page animates faster than the UI consumes frames.
pub struct FrameBuffer {
    inner: Mutex<FrameBufferState>,
}

struct FrameBufferState {
    latest: BTreeMap<u64, BrowserFrame>,
    dropped_frames: u64,
    total_frames: u64,
    max_tabs: usize,
}

impl Default for FrameBuffer {
    fn default() -> Self {
        Self::new(MAX_BUFFERED_TABS)
    }
}

impl FrameBuffer {
    pub fn new(max_tabs: usize) -> Self {
        Self {
            inner: Mutex::new(FrameBufferState {
                latest: BTreeMap::new(),
                dropped_frames: 0,
                total_frames: 0,
                max_tabs: max_tabs.max(1),
            }),
        }
    }

    pub fn push(&self, frame: BrowserFrame) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        state.total_frames = state.total_frames.saturating_add(1);
        if state.latest.contains_key(&frame.tab_id) {
            state.dropped_frames = state.dropped_frames.saturating_add(1);
        } else if state.latest.len() >= state.max_tabs {
            if let Some(oldest) = state.latest.keys().next().copied() {
                state.latest.remove(&oldest);
                state.dropped_frames = state.dropped_frames.saturating_add(1);
            }
        }
        state.latest.insert(frame.tab_id, frame);
    }

    pub fn latest(&self, tab_id: u64) -> Option<BrowserFrame> {
        self.inner.lock().ok()?.latest.get(&tab_id).cloned()
    }

    pub fn take_if_newer(&self, tab_id: u64, last_seen_seq: u64) -> Option<BrowserFrame> {
        let state = self.inner.lock().ok()?;
        let frame = state.latest.get(&tab_id)?;
        (frame.sequence > last_seen_seq).then(|| frame.clone())
    }

    pub fn remove(&self, tab_id: u64) {
        if let Ok(mut state) = self.inner.lock() {
            state.latest.remove(&tab_id);
        }
    }

    pub fn clear(&self) {
        if let Ok(mut state) = self.inner.lock() {
            state.latest.clear();
        }
    }

    pub fn stats(&self) -> (u64, u64, usize) {
        let Ok(state) = self.inner.lock() else {
            return (0, 0, 0);
        };
        (state.total_frames, state.dropped_frames, state.latest.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_conversion_and_binary_roundtrip() {
        let b64 = STANDARD.encode([10u8, 20, 30, 255, 25, 50, 100, 128]);
        let frame = BrowserFrame::from_cef_bgra_b64(7, 42, 2, 1, &b64).unwrap();
        assert_eq!(frame.data, vec![30, 20, 10, 255, 199, 100, 50, 128]);

        let wire = encode_binary_frame(&frame);
        let (header, payload) = decode_binary_frame(&wire).unwrap();
        assert_eq!(header.version, FRAME_PROTOCOL_VERSION);
        assert_eq!(header.format, PixelFormat::Rgba8);
        assert_eq!(header.tab_id, 7);
        assert_eq!(header.sequence, 42);
        assert_eq!(header.width, 2);
        assert_eq!(header.height, 1);
        assert_eq!(payload, frame.data.as_slice());
    }

    #[test]
    fn rejects_invalid_dimensions_and_corrupted_lengths() {
        let b64 = STANDARD.encode([1u8, 2, 3, 4]);
        assert!(BrowserFrame::from_cef_bgra_b64(1, 1, 0, 1, &b64).is_err());
        assert!(BrowserFrame::from_cef_bgra_b64(1, 1, 2, 1, &b64).is_err());
        assert!(decode_binary_frame(b"BAD!").is_err());
    }

    #[test]
    fn frame_buffer_coalesces_and_caps_memory() {
        let buf = FrameBuffer::new(2);
        for seq in 1..=5 {
            buf.push(BrowserFrame {
                tab_id: 1,
                sequence: seq,
                width: 1,
                height: 1,
                format: PixelFormat::Rgba8,
                data: vec![0, 0, 0, 255],
            });
        }
        buf.push(BrowserFrame {
            tab_id: 2,
            sequence: 1,
            width: 1,
            height: 1,
            format: PixelFormat::Rgba8,
            data: vec![0, 0, 0, 255],
        });
        buf.push(BrowserFrame {
            tab_id: 3,
            sequence: 1,
            width: 1,
            height: 1,
            format: PixelFormat::Rgba8,
            data: vec![0, 0, 0, 255],
        });
        let (total, dropped, buffered) = buf.stats();
        assert_eq!(total, 7);
        assert_eq!(dropped, 5);
        assert_eq!(buffered, 2);
        assert!(buf.latest(1).is_none());
        assert_eq!(buf.latest(3).unwrap().sequence, 1);
    }
}
