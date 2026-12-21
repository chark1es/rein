//! Bound input *before* line assembly. A bounded stderr ring cannot protect
//! the daemon from a worker that writes a never-ending line.
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};

/// Allow echoes of the full 80 MiB image allowance encoded as base64.
pub(crate) const FRAME_BYTES: usize = 128 * 1024 * 1024;
const DIAGNOSTIC_BYTES: usize = 4096;

pub(crate) struct Lines<R> {
    reader: BufReader<R>,
    limit: usize,
    diagnostic: bool,
    workload: std::sync::Weak<rein_resources::Tree>,
    /// The bytes of a line a cancelled read had already taken, so a reader
    /// that races `next_line` in a `select!` never loses part of a frame.
    partial: Vec<u8>,
}

impl<R: AsyncRead + Unpin> Lines<R> {
    pub(crate) fn protocol(reader: R, workload: std::sync::Weak<rein_resources::Tree>) -> Self {
        Self {
            reader: BufReader::new(reader),
            limit: FRAME_BYTES,
            diagnostic: false,
            workload,
            partial: Vec::new(),
        }
    }

    pub(crate) fn stderr(reader: R) -> Self {
        Self {
            reader: BufReader::new(reader),
            limit: DIAGNOSTIC_BYTES,
            diagnostic: true,
            workload: Default::default(),
            partial: Vec::new(),
        }
    }

    /// The next line, without its line ending.
    ///
    /// Cancel safe: `read_until` appends what it read to `partial` before it
    /// yields, and the next call continues that line.
    pub(crate) async fn next_line(&mut self) -> std::io::Result<Option<String>> {
        let budget = (self.limit as u64 + 1).saturating_sub(self.partial.len() as u64);
        (&mut self.reader)
            .take(budget)
            .read_until(b'\n', &mut self.partial)
            .await?;
        let mut bytes = std::mem::take(&mut self.partial);
        if bytes.is_empty() {
            return Ok(None);
        }
        if bytes.last() == Some(&b'\n') {
            bytes.pop();
            if bytes.last() == Some(&b'\r') {
                bytes.pop();
            }
        }
        if self.diagnostic {
            // Drain continuously, even for binary stderr or no newline.
            return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
        }
        if bytes.len() > self.limit {
            // Once the frame boundary is lost no more replies can be
            // delivered. End only this launch so the session can restart.
            if let Some(tree) = self.workload.upgrade() {
                tree.end_in_background();
            }
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "agent output exceeded Rein's frame memory limit",
            ));
        }
        // Keep the allocation for ordinary frames. One invalid byte should
        // not discard the rest of a worker's replies.
        Ok(Some(String::from_utf8(bytes).unwrap_or_else(|error| {
            String::from_utf8_lossy(error.as_bytes()).into_owned()
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader that races `next_line` against another branch keeps the
    /// part of a line read before the other branch won.
    #[tokio::test]
    async fn a_cancelled_read_keeps_the_part_of_the_line_it_took() {
        use tokio::io::AsyncWriteExt;
        let (mut writer, reader) = tokio::io::duplex(64);
        let mut lines = Lines::protocol(reader, Default::default());
        writer.write_all(b"{\"method\":").await.unwrap();
        let cut =
            tokio::time::timeout(std::time::Duration::from_millis(50), lines.next_line()).await;
        assert!(cut.is_err(), "half a line is not a line");
        writer
            .write_all(b"\"turn/started\"}\nnext\n")
            .await
            .unwrap();
        assert_eq!(
            lines.next_line().await.unwrap().as_deref(),
            Some("{\"method\":\"turn/started\"}")
        );
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("next"));
        drop(writer);
        assert_eq!(lines.next_line().await.unwrap(), None);
    }

    #[tokio::test]
    async fn diagnostics_drain_without_a_newline_or_valid_utf8() {
        let mut data = vec![0xff; 64 * 1024];
        data.extend_from_slice(b"\nlast\n");
        let mut lines = Lines::stderr(data.as_slice());
        let mut last = String::new();
        while let Some(line) = lines.next_line().await.unwrap() {
            assert!(line.len() <= (DIAGNOSTIC_BYTES + 1) * 3);
            last = line;
        }
        assert_eq!(last, "last");
    }

    #[tokio::test]
    async fn invalid_utf8_does_not_end_the_protocol_stream() {
        let mut lines = Lines::protocol(&b"a\xffb\nnext\n"[..], Default::default());
        assert_eq!(lines.next_line().await.unwrap().unwrap(), "a�b");
        assert_eq!(lines.next_line().await.unwrap().unwrap(), "next");
    }

    #[tokio::test]
    async fn protocol_never_parses_a_partial_frame() {
        let mut lines = Lines::protocol(&b"abcd\nabcde"[..], Default::default());
        lines.limit = 4;
        assert_eq!(lines.next_line().await.unwrap().unwrap(), "abcd");
        assert_eq!(
            lines.next_line().await.unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
    }
}
