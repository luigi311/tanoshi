use async_graphql::{SimpleObject, connection::CursorType, scalar};
use base64::{Engine, engine::general_purpose};
use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use tanoshi_lib::prelude::Input;

use crate::domain::entities::{
    download::DownloadedChapterCursor, history::HistoryCursor, library::LibraryUpdateCursor,
};

/// Keeps every digit, so that a cursor is exactly where its entry is.
const TIMESTAMP: &str = "%Y-%m-%d %H:%M:%S%.9f";

fn parse_timestamp(value: &str) -> chrono::ParseResult<NaiveDateTime> {
    NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f")
}

fn decode_text(cursor: &str) -> anyhow::Result<String> {
    Ok(String::from_utf8(
        general_purpose::STANDARD.decode(cursor)?,
    )?)
}

impl CursorType for LibraryUpdateCursor {
    type Error = anyhow::Error;

    fn decode_cursor(s: &str) -> Result<Self, Self::Error> {
        let decoded = decode_text(s)?;
        let parts: Vec<_> = decoded.split('#').collect();
        let ["updates", uploaded, number, chapter_id] = parts[..] else {
            anyhow::bail!("invalid updates cursor");
        };
        let number: f64 = number.parse()?;
        // It can't be compared, so nothing would come after it.
        anyhow::ensure!(!number.is_nan(), "invalid updates cursor");
        Ok(Self {
            uploaded: parse_timestamp(uploaded)?,
            number,
            chapter_id: chapter_id.parse()?,
        })
    }

    fn encode_cursor(&self) -> String {
        general_purpose::STANDARD.encode(format!(
            "updates#{}#{}#{}",
            self.uploaded.format(TIMESTAMP),
            self.number,
            self.chapter_id,
        ))
    }
}

impl CursorType for DownloadedChapterCursor {
    type Error = anyhow::Error;

    fn decode_cursor(s: &str) -> Result<Self, Self::Error> {
        let decoded = decode_text(s)?;
        let parts: Vec<_> = decoded.split('#').collect();
        let ["downloads", date_added, id] = parts[..] else {
            anyhow::bail!("invalid downloads cursor");
        };
        Ok(Self {
            date_added: parse_timestamp(date_added)?,
            id: id.parse()?,
        })
    }

    fn encode_cursor(&self) -> String {
        general_purpose::STANDARD.encode(format!(
            "downloads#{}#{}",
            self.date_added.format(TIMESTAMP),
            self.id,
        ))
    }
}

impl CursorType for HistoryCursor {
    type Error = anyhow::Error;

    fn decode_cursor(s: &str) -> Result<Self, Self::Error> {
        let decoded = decode_text(s)?;
        let parts: Vec<_> = decoded.split('#').collect();
        let (read_at, id) = match parts.as_slice() {
            ["history", timestamp, id] => (parse_timestamp(timestamp)?, *id),
            // Accept cursors issued before history acquired full precision.
            [timestamp, id] => (
                chrono::DateTime::from_timestamp(timestamp.parse()?, 0)
                    .ok_or_else(|| anyhow::anyhow!("invalid history cursor timestamp"))?
                    .naive_utc(),
                *id,
            ),
            _ => anyhow::bail!("invalid history cursor"),
        };
        Ok(Self {
            read_at,
            manga_id: id.parse()?,
        })
    }

    fn encode_cursor(&self) -> String {
        general_purpose::STANDARD.encode(format!(
            "history#{}#{}",
            self.read_at.format(TIMESTAMP),
            self.manga_id,
        ))
    }
}

#[derive(Debug, Clone, SimpleObject)]
pub struct ReadProgress {
    pub at: NaiveDateTime,
    pub last_page: i64,
    pub is_complete: bool,
}

#[derive(Deserialize, Serialize)]
pub struct InputList(pub Vec<Input>);

scalar!(InputList);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_cursors_preserve_nanoseconds_and_accept_legacy_cursors() {
        let cursor = HistoryCursor {
            read_at: NaiveDateTime::parse_from_str(
                "2026-09-10 12:00:00.123456789",
                "%Y-%m-%d %H:%M:%S%.f",
            )
            .unwrap(),
            manga_id: 42,
        };
        assert_eq!(
            HistoryCursor::decode_cursor(&cursor.encode_cursor()).unwrap(),
            cursor
        );
        let legacy = general_purpose::STANDARD
            .encode(format!("{}#42", cursor.read_at.and_utc().timestamp()));
        let decoded = HistoryCursor::decode_cursor(&legacy).unwrap();
        assert_eq!(decoded.manga_id, 42);
        assert_eq!(
            decoded.read_at.and_utc().timestamp(),
            cursor.read_at.and_utc().timestamp()
        );
        assert_eq!(decoded.read_at.and_utc().timestamp_subsec_nanos(), 0);
    }

    #[test]
    fn malformed_cursors_return_errors() {
        fn fails<C: CursorType>(cursor: &str) -> bool {
            C::decode_cursor(cursor).is_err()
        }

        let uploaded = parse_timestamp("2026-09-10 12:00:00.123456789").unwrap();
        let update = LibraryUpdateCursor {
            uploaded,
            number: 10.1,
            chapter_id: 42,
        };
        let download = DownloadedChapterCursor {
            date_added: uploaded,
            id: 42,
        };
        let [update_text, download_text] = [update.encode_cursor(), download.encode_cursor()];
        assert_eq!(
            LibraryUpdateCursor::decode_cursor(&update_text).unwrap(),
            update
        );
        assert_eq!(
            DownloadedChapterCursor::decode_cursor(&download_text).unwrap(),
            download
        );
        assert!(fails::<DownloadedChapterCursor>(&update_text));
        assert!(fails::<LibraryUpdateCursor>(&download_text));

        assert!(fails::<LibraryUpdateCursor>("invalid base64"));
        assert!(fails::<DownloadedChapterCursor>("invalid base64"));
        for payload in [
            "",
            "1",
            // Cursors of older versions, which don't have the whole position.
            "1789041600#42",
            "updates",
            "updates#2026-09-10 12:00:00#1",
            "updates#2026-09-10 12:00:00#1#42#3",
            "updates#1789041600#1#42",
            "updates#2026-09-10 12:00:00#NaN#42",
            "updates#2026-09-10 12:00:00#one#42",
            "updates#2026-09-10 12:00:00#1#9223372036854775808",
            "downloads",
            "downloads#2026-09-10 12:00:00",
            "downloads#2026-09-10 12:00:00#42#3",
            "downloads#2026-99-10 12:00:00#42",
            "downloads#2026-09-10 12:00:00#id",
        ] {
            let cursor = general_purpose::STANDARD.encode(payload);
            assert!(fails::<LibraryUpdateCursor>(&cursor), "{payload}");
            assert!(fails::<DownloadedChapterCursor>(&cursor), "{payload}");
        }
    }

    #[test]
    fn malformed_history_cursors_return_errors() {
        assert!(HistoryCursor::decode_cursor("invalid base64").is_err());
        for payload in [
            "",
            "1",
            "1#2#3",
            "history#not-a-date#1",
            "history#2026-01-01 00:00:00#bad-id",
            "9223372036854775807#1",
        ] {
            assert!(
                HistoryCursor::decode_cursor(&general_purpose::STANDARD.encode(payload)).is_err(),
                "{payload}"
            );
        }
    }
}
