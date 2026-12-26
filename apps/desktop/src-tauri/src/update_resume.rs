//! Carrying an update download over a dropped connection (ADR-261), as
//! `reind update` does (ADR-227).
//!
//! Pure: `updates.rs` sends the requests and writes the file; this decides
//! what each answer means for the bytes already held. A resume names the file
//! it continues (`If-Range` with its `ETag` or `Last-Modified`), and the
//! answer must continue exactly that file from exactly there. Anything else
//! starts over. The finished file is checked against its signature either
//! way, so a resume can never install other bytes.

use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{
    CONTENT_LENGTH, CONTENT_RANGE, ETAG, HeaderMap, HeaderValue, IF_RANGE, LAST_MODIFIED, RANGE,
};

/// How many more times a download is tried after a brief failure.
pub const RETRIES: u32 = 3;

/// The wait before retry `retry` (from 0): 2, 4, 8 s.
pub fn wait(retry: u32) -> Duration {
    Duration::from_secs(2_u64 << retry.min(4))
}

/// What is held of the file being downloaded.
#[derive(Debug, Default)]
pub struct Held {
    /// Bytes in the part file.
    pub bytes: u64,
    /// The file's size, once an answer said it.
    pub total: Option<u64>,
    /// What names this exact file, for `If-Range`.
    validator: Option<HeaderValue>,
}

/// What an answer means for the held bytes.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// Its body continues them.
    Continues,
    /// Its body is the whole file: drop what is held first.
    Whole,
    /// They are the whole file already.
    Complete,
    /// Try again after a wait, keeping them.
    Retry(String),
    /// Try again after a wait, from the first byte.
    StartOver(String),
    /// Trying again would not help.
    Fail(String),
}

impl Held {
    /// The headers that ask for the rest of the file; none for the start.
    pub fn resume_headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if self.bytes == 0 {
            return headers;
        }
        if let Ok(range) = HeaderValue::from_str(&format!("bytes={}-", self.bytes)) {
            headers.insert(RANGE, range);
            if let Some(validator) = &self.validator {
                headers.insert(IF_RANGE, validator.clone());
            }
        }
        headers
    }

    /// Reads an answer to a request with [`Held::resume_headers`].
    pub fn on_answer(&mut self, status: StatusCode, headers: &HeaderMap) -> Answer {
        let text = |name| headers.get(name).and_then(|value| value.to_str().ok());
        let range = text(CONTENT_RANGE).and_then(content_range);
        if self.bytes > 0 && status == StatusCode::RANGE_NOT_SATISFIABLE {
            let size = range.and_then(|range| range.total).or(self.total);
            return if size == Some(self.bytes) && self.total.is_none_or(|total| size == Some(total))
            {
                Answer::Complete
            } else {
                self.start_over("the server could not continue the download")
            };
        }
        if !status.is_success() {
            let reason = format!("the download answered with status {status}");
            let brief = status.is_server_error()
                || status == StatusCode::TOO_MANY_REQUESTS
                || status == StatusCode::REQUEST_TIMEOUT;
            return if brief {
                Answer::Retry(reason)
            } else {
                Answer::Fail(reason)
            };
        }
        let validator = validator(headers);
        if status != StatusCode::PARTIAL_CONTENT {
            *self = Self {
                bytes: 0,
                total: text(CONTENT_LENGTH).and_then(|value| value.parse().ok()),
                validator,
            };
            return Answer::Whole;
        }
        let fits =
            range.as_ref().is_some_and(|range| {
                range.span.is_some_and(|(first, last)| {
                    let size = range.total.or(self.total);
                    first == self.bytes && size.is_none_or(|size| last + 1 == size)
                }) && (range.total.is_none() || self.total.is_none() || range.total == self.total)
            }) && (validator.is_none() || self.validator.is_none() || validator == self.validator);
        if !fits {
            return self.start_over("a partial answer does not continue the download");
        }
        self.total = range.and_then(|range| range.total).or(self.total);
        Answer::Continues
    }

    /// The body ended without an error. `Ok` when the file is whole as far as
    /// can be told.
    pub fn on_end(&mut self) -> Result<(), Answer> {
        match self.total {
            Some(total) if self.bytes < total => {
                Err(Answer::Retry("the download ended early".to_owned()))
            }
            Some(total) if self.bytes > total => {
                Err(self.start_over("the download is longer than its declared size"))
            }
            _ => Ok(()),
        }
    }

    fn start_over(&mut self, reason: &str) -> Answer {
        *self = Self::default();
        Answer::StartOver(reason.to_owned())
    }
}

/// A `Content-Range` header: `bytes 4-9/10`, or `bytes */10` with a `416`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ContentRange {
    span: Option<(u64, u64)>,
    total: Option<u64>,
}

fn content_range(value: &str) -> Option<ContentRange> {
    let (span, total) = value.trim().strip_prefix("bytes ")?.split_once('/')?;
    let total = match total {
        "*" => None,
        total => Some(total.parse().ok()?),
    };
    let span = match span {
        "*" => None,
        span => {
            let (first, last) = span.split_once('-')?;
            let (first, last): (u64, u64) = (first.parse().ok()?, last.parse().ok()?);
            // `last` below the largest number, so its end can be added up.
            (first <= last && last < total.unwrap_or(u64::MAX)).then_some(())?;
            Some((first, last))
        }
    };
    Some(ContentRange { span, total })
}

/// What `If-Range` may name: a strong `ETag`, else `Last-Modified`.
fn validator(headers: &HeaderMap) -> Option<HeaderValue> {
    headers
        .get(ETAG)
        .filter(|tag| !tag.as_bytes().starts_with(b"W/"))
        .or_else(|| headers.get(LAST_MODIFIED))
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(reqwest::header::HeaderName, &str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(name, value)| (name.clone(), HeaderValue::from_str(value).unwrap()))
            .collect()
    }

    /// Four of ten bytes of the file tagged "v1".
    fn broke_off() -> Held {
        let mut held = Held::default();
        assert!(held.resume_headers().is_empty());
        let first = headers(&[(ETAG, "\"v1\""), (CONTENT_LENGTH, "10")]);
        assert_eq!(held.on_answer(StatusCode::OK, &first), Answer::Whole);
        held.bytes = 4;
        held
    }

    #[test]
    fn a_dropped_download_goes_on_where_it_stopped() {
        let mut held = broke_off();
        let asked = held.resume_headers();
        assert_eq!(asked[RANGE], "bytes=4-");
        assert_eq!(asked[IF_RANGE], "\"v1\"");
        // A server that is still coming back takes nothing away.
        assert!(matches!(
            held.on_answer(StatusCode::BAD_GATEWAY, &HeaderMap::new()),
            Answer::Retry(_)
        ));
        let rest = headers(&[(ETAG, "\"v1\""), (CONTENT_RANGE, "bytes 4-9/10")]);
        assert_eq!(
            held.on_answer(StatusCode::PARTIAL_CONTENT, &rest),
            Answer::Continues
        );
        held.bytes = 9;
        assert!(matches!(held.on_end(), Err(Answer::Retry(_))));
        held.bytes = 10;
        assert_eq!(held.on_end(), Ok(()));
    }

    #[test]
    fn a_part_that_does_not_continue_the_file_starts_over() {
        for misfit in [
            // Another size, another file, another start, a short part, none.
            headers(&[(ETAG, "\"v1\""), (CONTENT_RANGE, "bytes 4-11/12")]),
            headers(&[(ETAG, "\"v2\""), (CONTENT_RANGE, "bytes 4-9/10")]),
            headers(&[(ETAG, "\"v1\""), (CONTENT_RANGE, "bytes 2-9/10")]),
            headers(&[(ETAG, "\"v1\""), (CONTENT_RANGE, "bytes 4-6/10")]),
            headers(&[(ETAG, "\"v1\"")]),
        ] {
            let mut held = broke_off();
            assert!(matches!(
                held.on_answer(StatusCode::PARTIAL_CONTENT, &misfit),
                Answer::StartOver(_)
            ));
            assert!(held.resume_headers().is_empty(), "{misfit:?}");
        }
    }

    #[test]
    fn a_changed_file_or_a_server_without_ranges_sends_it_whole() {
        let mut held = broke_off();
        let changed = headers(&[(ETAG, "\"v2\""), (CONTENT_LENGTH, "12")]);
        assert_eq!(held.on_answer(StatusCode::OK, &changed), Answer::Whole);
        assert_eq!((held.bytes, held.total), (0, Some(12)));
        held.bytes = 13;
        assert!(matches!(held.on_end(), Err(Answer::StartOver(_))));
    }

    #[test]
    fn a_416_ends_the_download_only_when_all_of_it_is_held() {
        let whole = headers(&[(CONTENT_RANGE, "bytes */10")]);
        let mut held = broke_off();
        assert!(matches!(
            held.on_answer(StatusCode::RANGE_NOT_SATISFIABLE, &whole),
            Answer::StartOver(_)
        ));
        let mut held = broke_off();
        held.bytes = 10;
        assert_eq!(
            held.on_answer(StatusCode::RANGE_NOT_SATISFIABLE, &whole),
            Answer::Complete
        );
    }

    #[test]
    fn a_missing_file_is_not_asked_for_again() {
        for status in [StatusCode::NOT_FOUND, StatusCode::FORBIDDEN] {
            assert!(matches!(
                broke_off().on_answer(status, &HeaderMap::new()),
                Answer::Fail(_)
            ));
        }
        for status in [
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::REQUEST_TIMEOUT,
            StatusCode::SERVICE_UNAVAILABLE,
        ] {
            assert!(matches!(
                broke_off().on_answer(status, &HeaderMap::new()),
                Answer::Retry(_)
            ));
        }
    }

    #[test]
    fn a_weak_tag_never_names_a_file() {
        let date = "Tue, 01 Dec 2026 10:00:00 GMT";
        assert_eq!(
            validator(&headers(&[(ETAG, "W/\"v1\""), (LAST_MODIFIED, date)])).unwrap(),
            date
        );
        assert!(validator(&headers(&[(ETAG, "W/\"v1\"")])).is_none());
    }

    #[test]
    fn the_waits_double() {
        assert_eq!([0, 1, 2].map(|retry| wait(retry).as_secs()), [2, 4, 8]);
    }

    #[test]
    fn content_ranges_are_read_strictly() {
        let read = |value| content_range(value).map(|range| (range.span, range.total));
        assert_eq!(read("bytes 4-9/10"), Some((Some((4, 9)), Some(10))));
        assert_eq!(read("bytes 4-9/*"), Some((Some((4, 9)), None)));
        assert_eq!(read("bytes */10"), Some((None, Some(10))));
        assert_eq!(read("bytes 4-10/10"), None);
        assert_eq!(read("bytes 9-4/10"), None);
        assert_eq!(read("items 4-9/10"), None);
    }
}
