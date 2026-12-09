//! Bounded SSE framing over owned transport bytes.

use openproxy_types::error::{CoreError, Result};

pub struct SseParser {
    buffer: bytes::Bytes,
    max_line_bytes: usize,
    scanned: usize,
}

impl SseParser {
    pub fn new(max_line_bytes: usize) -> Self {
        Self {
            buffer: bytes::Bytes::new(),
            max_line_bytes,
            scanned: 0,
        }
    }

    pub(crate) fn zeroize_buffer(&mut self) {
        let _ = openproxy_types::zdr::zeroize_bytes_if_unique(&mut self.buffer);
        self.scanned = 0;
    }

    pub fn push(&mut self, chunk: &[u8]) -> Result<()> {
        self.push_bytes(bytes::Bytes::copy_from_slice(chunk))
    }

    /// Retain transport storage. Only fragmented lines require a copy.
    pub fn push_bytes(&mut self, chunk: bytes::Bytes) -> Result<()> {
        let len = self.buffer.len().saturating_add(chunk.len());
        if len > self.max_line_bytes {
            return Err(CoreError::UpstreamConnection(format!(
                "SSE line buffer exceeded {} bytes (memory-DoS guard)",
                self.max_line_bytes
            )));
        }
        if self.buffer.is_empty() {
            self.buffer = chunk;
        } else if !chunk.is_empty() {
            let previous = std::mem::take(&mut self.buffer);
            let mut joined = previous.try_into_mut().unwrap_or_else(|shared| {
                let mut joined = bytes::BytesMut::with_capacity(len);
                joined.extend_from_slice(&shared);
                joined
            });
            joined.extend_from_slice(&chunk);
            self.buffer = joined.freeze();
        }
        Ok(())
    }

    fn newline(&mut self) -> Option<usize> {
        // Fragmented lines must not rescan the entire prefix on each read:
        // one-byte transport fragments otherwise turn framing into O(n²).
        match memchr::memchr(b'\n', self.buffer.get(self.scanned..)?) {
            Some(relative) => {
                let pos = self.scanned + relative;
                self.scanned = 0;
                Some(pos)
            }
            None => {
                self.scanned = self.buffer.len();
                None
            }
        }
    }

    pub fn next_line(&mut self) -> Option<bytes::Bytes> {
        use bytes::Buf;
        let pos = self.newline()?;
        let line = self.buffer.split_to(pos);
        self.buffer.advance(1);
        Some(line)
    }

    /// Preserve complete OpenAI frames so passthrough needs no allocation.
    /// A split delimiter falls back to line framing without delaying a token.
    pub fn next_openai_frame(&mut self) -> Option<bytes::Bytes> {
        let pos = self.newline()?;
        let line_end = pos + 1;
        let tail = self.buffer.get(line_end..).unwrap_or_default();
        let delimiter = if tail.starts_with(b"\n") {
            1
        } else if tail.starts_with(b"\r\n") {
            2
        } else {
            0
        };
        Some(self.buffer.split_to(line_end + delimiter))
    }

    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    pub fn remaining_bytes(&self) -> &[u8] {
        &self.buffer
    }
}

#[cfg(test)]
#[path = "../../tests/unit/sse__framing.rs"]
mod tests;
