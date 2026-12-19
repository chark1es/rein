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
}

impl<R: AsyncRead + Unpin> Lines<R> {
    pub(crate) fn protocol(reader: R, workload: std::sync::Weak<rein_resources::Tree>) -> Self {
        Self {
            reader: BufReader::new(reader),
            limit: FRAME_BYTES,
            diagnostic: false,
            workload,
        }
    }

    pub(crate) fn stderr(reader: R) -> Self {
        Self {
            reader: BufReader::new(reader),
            limit: DIAGNOSTIC_BYTES,
            diagnostic: true,
            workload: Default::default(),
        }
    }

    pub(crate) async fn next_line(&mut self) -> std::io::Result<Option<String>> {
        let mut bytes = Vec::new();
        let n = (&mut self.reader)
            .take(self.limit as u64 + 1)
            .read_until(b'\n', &mut bytes)
            .await?;
        if n == 0 {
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
