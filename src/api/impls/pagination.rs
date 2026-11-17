use std::cmp::Ordering;
use std::fmt::Display;
use std::time::SystemTime;

use base64::{engine::general_purpose::URL_SAFE, Engine};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaginationCursor<T> {
    time: SystemTime,
    value: T,
    descending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paginated<T> {
    pub items: Vec<T>,
    pub next_token: Option<String>,
}

/// Page size applied when a caller omits `limit`.
///
/// Matches the `default: 100` (and `maximum: 100`) that every paginated
/// endpoint declares for its `limit` parameter in `src/api/openapi.yml`. The
/// generated query models leave it optional, so an omitted `limit` used to
/// return the entire table.
pub const DEFAULT_PAGE_LIMIT: u32 = 100;

/// Upper bound every paginated endpoint documents for `limit`.
pub const MAX_PAGE_LIMIT: u32 = 100;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PaginationError {
    #[error("error decoding cursor: {0}")]
    DecodeCursor(String),
    #[error("invalid cursor format")]
    InvalidCursorFormat,
    #[error("invalid cursor format (not utf-8): {0}")]
    InvalidCursorUtf8(String),
    #[error("invalid timestamp format in cursor: {0}")]
    InvalidCursorTimestamp(String),
    #[error("invalid cursor value: {0}")]
    InvalidCursorValue(String),
}

impl<T> PaginationCursor<T> {
    pub fn new(time: SystemTime, value: T, descending: bool) -> Self {
        Self {
            time,
            value,
            descending,
        }
    }

    pub fn new_descending(time: SystemTime, value: T) -> Self {
        Self::new(time, value, true)
    }

    pub fn new_ascending(time: SystemTime, value: T) -> Self {
        Self::new(time, value, false)
    }

    pub fn time(&self) -> SystemTime {
        self.time
    }

    pub fn value(&self) -> &T {
        &self.value
    }

    pub fn is_descending(&self) -> bool {
        self.descending
    }

    pub fn parse(token: &str) -> Result<Self, PaginationError>
    where
        T: for<'a> TryFrom<&'a str>,
        for<'a> <T as TryFrom<&'a str>>::Error: ToString,
    {
        let decoded = URL_SAFE
            .decode(token)
            .map_err(|err| PaginationError::DecodeCursor(err.to_string()))?;
        let decoded = String::from_utf8(decoded)
            .map_err(|err| PaginationError::InvalidCursorUtf8(err.to_string()))?;
        let (timestamp, encoded_value) = decoded
            .split_once("__")
            .ok_or(PaginationError::InvalidCursorFormat)?;
        let (value, descending) = match encoded_value.rsplit_once("__") {
            Some((value, "asc")) => (value, false),
            Some(_) => return Err(PaginationError::InvalidCursorFormat),
            None => (encoded_value, true),
        };
        let cursor_time = chrono::DateTime::parse_from_rfc3339(timestamp)
            .map_err(|err| PaginationError::InvalidCursorTimestamp(err.to_string()))?
            .with_timezone(&chrono::Utc);
        let value = T::try_from(value)
            .map_err(|err| PaginationError::InvalidCursorValue(err.to_string()))?;

        Ok(Self::new(SystemTime::from(cursor_time), value, descending))
    }

    /// Applies the documented `limit` default shared by every paginated
    /// endpoint (`src/api/openapi.yml`).
    fn resolve_limit(limit: Option<u32>) -> u32 {
        limit.unwrap_or(DEFAULT_PAGE_LIMIT)
    }

    pub fn paginate_sorted<Item>(
        &self,
        mut items: Vec<Item>,
        limit: Option<u32>,
        mut compare_cursor: impl FnMut(&Item, &Self) -> Ordering,
        mut to_cursor: impl FnMut(&Item) -> Self,
    ) -> Paginated<Item>
    where
        T: Display,
    {
        // Input is already ordered, so this only filters, pages, and derives
        // the continuation token.
        let limit = Self::resolve_limit(limit);
        if limit == 0 {
            return Paginated {
                items: Vec::new(),
                next_token: None,
            };
        }

        items.retain(|item| compare_cursor(item, self) == Ordering::Greater);

        let page_size = limit as usize;
        let next_token =
            (items.len() > page_size).then(|| to_cursor(&items[page_size - 1]).encode());
        if items.len() > page_size {
            items.truncate(page_size);
        }

        Paginated { items, next_token }
    }
}

impl<T> PaginationCursor<T>
where
    T: Display,
{
    pub fn encode(&self) -> String {
        let mut raw = format!(
            "{}__{}",
            chrono::DateTime::<chrono::Utc>::from(self.time)
                .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
            self.value,
        );
        if !self.descending {
            raw.push_str("__asc");
        }
        URL_SAFE.encode(raw)
    }
}

impl<T> PaginationCursor<T>
where
    T: Ord,
{
    pub fn compare(
        descending: bool,
        a_time: SystemTime,
        a_value: &T,
        b_time: SystemTime,
        b_value: &T,
    ) -> Ordering {
        let time_order = if descending {
            b_time.cmp(&a_time)
        } else {
            a_time.cmp(&b_time)
        };
        time_order.then_with(|| {
            if descending {
                a_value.cmp(b_value)
            } else {
                b_value.cmp(a_value)
            }
        })
    }

    pub fn compare_desc(
        a_time: SystemTime,
        a_value: &T,
        b_time: SystemTime,
        b_value: &T,
    ) -> Ordering {
        Self::compare(true, a_time, a_value, b_time, b_value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
    struct TestId(u32);

    impl std::fmt::Display for TestId {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            self.0.fmt(f)
        }
    }

    impl TryFrom<&str> for TestId {
        type Error = std::num::ParseIntError;

        fn try_from(value: &str) -> Result<Self, Self::Error> {
            value.parse().map(Self)
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct TestItem {
        created_at: SystemTime,
        id: TestId,
    }

    fn item(id: u32, created_at: SystemTime) -> TestItem {
        TestItem {
            created_at,
            id: TestId(id),
        }
    }

    fn sort_test_items(a: &TestItem, b: &TestItem) -> Ordering {
        PaginationCursor::compare_desc(a.created_at, &a.id, b.created_at, &b.id)
    }

    fn compare_test_item_cursor(item: &TestItem, cursor: &PaginationCursor<TestId>) -> Ordering {
        PaginationCursor::compare_desc(item.created_at, &item.id, cursor.time(), cursor.value())
    }

    fn cursor_for_test_item(item: &TestItem) -> PaginationCursor<TestId> {
        PaginationCursor::new_descending(item.created_at, item.id.clone())
    }

    fn encode_raw_cursor(timestamp: &str, value: &str) -> String {
        URL_SAFE.encode(format!("{timestamp}__{value}"))
    }

    #[test]
    fn parse_next_token_valid() {
        let ts = UNIX_EPOCH + Duration::from_secs(1_767_225_600);
        let token = encode_raw_cursor("2026-01-01T00:00:00Z", "2");

        let cursor = PaginationCursor::<TestId>::parse(&token).unwrap();

        assert_eq!(cursor.time(), ts);
        assert_eq!(cursor.value().to_string(), "2");
        assert!(cursor.is_descending());
    }

    #[test]
    fn parse_next_token_asc_direction() {
        let timestamp = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let token = PaginationCursor::new(SystemTime::from(timestamp), TestId(2), false).encode();

        let cursor = PaginationCursor::<TestId>::parse(&token).unwrap();

        assert_eq!(cursor.value().to_string(), "2");
        assert!(!cursor.is_descending());
    }

    #[test]
    fn parse_next_token_invalid_returns_error() {
        let err = PaginationCursor::<TestId>::parse("not-base64").unwrap_err();
        assert!(matches!(err, PaginationError::DecodeCursor(_)));
    }

    #[test]
    fn parse_next_token_empty_returns_error() {
        let err = PaginationCursor::<TestId>::parse("").unwrap_err();
        assert_eq!(err, PaginationError::InvalidCursorFormat);
    }

    #[test]
    fn parse_next_token_invalid_format_returns_error() {
        let token = URL_SAFE.encode("2026-01-01T00:00:00Z-only");
        let err = PaginationCursor::<TestId>::parse(&token).unwrap_err();
        assert_eq!(err, PaginationError::InvalidCursorFormat);
    }

    #[test]
    fn parse_next_token_invalid_utf8_returns_error() {
        let token = URL_SAFE.encode([0xff, 0xfe, 0xfd]);
        let err = PaginationCursor::<TestId>::parse(&token).unwrap_err();
        assert!(matches!(err, PaginationError::InvalidCursorUtf8(_)));
    }

    #[test]
    fn parse_next_token_invalid_timestamp_returns_error() {
        let token = URL_SAFE.encode("bad-timestamp__1");
        let err = PaginationCursor::<TestId>::parse(&token).unwrap_err();
        assert!(matches!(err, PaginationError::InvalidCursorTimestamp(_)));
    }

    #[test]
    fn parse_next_token_invalid_value_returns_error() {
        let token = encode_raw_cursor("2026-01-01T00:00:00Z", "not-a-number");
        let err = PaginationCursor::<TestId>::parse(&token).unwrap_err();
        assert!(matches!(err, PaginationError::InvalidCursorValue(_)));
    }

    #[test]
    fn paginate_sorted_filters_by_cursor() {
        let t1 = UNIX_EPOCH + Duration::from_secs(200);
        let t2 = UNIX_EPOCH + Duration::from_secs(100);

        let mut items = vec![item(3, t1), item(1, t1), item(2, t2), item(4, t2)];
        items.sort_by(sort_test_items);

        let cursor = PaginationCursor::new_descending(t1, TestId(1));
        let out = cursor.paginate_sorted(
            items,
            Some(2),
            compare_test_item_cursor,
            cursor_for_test_item,
        );

        let ids: Vec<_> = out.items.into_iter().map(|m| m.id.0).collect();
        assert_eq!(ids, vec![3, 2]);
    }

    #[test]
    fn paginate_sorted_ascending_uses_descending_id_tie_breaker() {
        let timestamp = UNIX_EPOCH + Duration::from_secs(100);
        let items = || {
            let mut items = vec![item(1, timestamp), item(2, timestamp)];
            items.sort_by(|a, b| {
                PaginationCursor::compare(false, a.created_at, &a.id, b.created_at, &b.id)
            });
            items
        };
        let compare_ascending_cursor = |item: &TestItem, cursor: &PaginationCursor<TestId>| {
            PaginationCursor::compare(
                false,
                item.created_at,
                &item.id,
                cursor.time(),
                cursor.value(),
            )
        };
        let cursor_for_ascending =
            |item: &TestItem| PaginationCursor::new_ascending(item.created_at, item.id.clone());

        let first_page = PaginationCursor::new_ascending(timestamp, TestId(u32::MAX))
            .paginate_sorted(
                items(),
                Some(1),
                compare_ascending_cursor,
                cursor_for_ascending,
            );
        assert_eq!(first_page.items[0].id, TestId(2));

        let next_token = first_page
            .next_token
            .expect("ascending page should have a cursor");
        let next_cursor = PaginationCursor::<TestId>::parse(&next_token).unwrap();
        let second_page = next_cursor.paginate_sorted(
            items(),
            Some(1),
            compare_ascending_cursor,
            cursor_for_ascending,
        );
        assert_eq!(second_page.items[0].id, TestId(1));
    }

    #[test]
    fn paginate_sorted_returns_none_next_token_when_page_not_full_or_limit_missing_or_invalid() {
        let t = UNIX_EPOCH + Duration::from_secs(100);
        let items = || {
            let mut items = vec![item(1, t)];
            items.sort_by(sort_test_items);
            items
        };
        let cursor = PaginationCursor::new_descending(SystemTime::now(), TestId(u32::MAX));

        let paginate = |limit| {
            cursor.paginate_sorted(
                items(),
                limit,
                compare_test_item_cursor,
                cursor_for_test_item,
            )
        };

        assert_eq!(paginate(Some(2)).next_token, None);
        assert_eq!(paginate(Some(3)).next_token, None);
        assert_eq!(paginate(Some(0)).next_token, None);
        assert_eq!(paginate(None).next_token, None);
    }

    #[test]
    fn paginate_sorted_applies_documented_default_when_limit_is_omitted() {
        // `limit` is documented with `default: 100` on every paginated
        // endpoint; an omitted limit must not return the whole table.
        let t = UNIX_EPOCH + Duration::from_secs(100);
        let mut items: Vec<_> = (0..DEFAULT_PAGE_LIMIT + 5)
            .map(|id| item(id, t + Duration::from_secs(u64::from(id))))
            .collect();
        items.sort_by(sort_test_items);

        let out = PaginationCursor::new_descending(SystemTime::now(), TestId(u32::MAX))
            .paginate_sorted(items, None, compare_test_item_cursor, cursor_for_test_item);

        assert_eq!(out.items.len(), DEFAULT_PAGE_LIMIT as usize);
        assert!(out.next_token.is_some(), "more items should page forward");
    }

    #[test]
    fn paginate_sorted_returns_next_token_when_more_items_than_limit() {
        let t1 = UNIX_EPOCH + Duration::from_secs(200);
        let t2 = UNIX_EPOCH + Duration::from_secs(100);
        let t3 = UNIX_EPOCH + Duration::from_secs(50);
        let mut items = vec![item(3, t1), item(2, t2), item(1, t3)];
        items.sort_by(sort_test_items);
        let out = PaginationCursor::new_descending(SystemTime::now(), TestId(u32::MAX))
            .paginate_sorted(
                items,
                Some(2),
                compare_test_item_cursor,
                cursor_for_test_item,
            );

        assert_eq!(out.items.len(), 2);
        let decoded =
            String::from_utf8(URL_SAFE.decode(out.next_token.expect("token")).unwrap()).unwrap();
        assert_eq!(decoded, "1970-01-01T00:01:40.000000000Z__2");
    }

    #[test]
    fn paginate_sorted_returns_no_token_when_items_exactly_fill_page() {
        let t1 = UNIX_EPOCH + Duration::from_secs(200);
        let t2 = UNIX_EPOCH + Duration::from_secs(100);
        let mut items = vec![item(3, t1), item(2, t2)];
        items.sort_by(sort_test_items);
        let out = PaginationCursor::new_descending(SystemTime::now(), TestId(u32::MAX))
            .paginate_sorted(
                items,
                Some(2),
                compare_test_item_cursor,
                cursor_for_test_item,
            );

        assert_eq!(out.items.len(), 2);
        assert_eq!(out.next_token, None);
    }

    #[test]
    fn compare_orders_by_time_and_direction() {
        let t1 = UNIX_EPOCH + Duration::from_secs(100);
        let t2 = UNIX_EPOCH + Duration::from_secs(200);
        let id1 = TestId(1);
        let id2 = TestId(2);

        assert_eq!(
            PaginationCursor::compare(true, t2, &id1, t1, &id2),
            Ordering::Less
        );
        assert_eq!(
            PaginationCursor::compare(true, t1, &id1, t1, &id2),
            Ordering::Less
        );
        assert_eq!(
            PaginationCursor::compare_desc(t2, &id1, t1, &id2),
            Ordering::Less
        );
        assert_eq!(
            PaginationCursor::compare(false, t1, &id1, t2, &id2),
            Ordering::Less
        );
        assert_eq!(
            PaginationCursor::compare(false, t1, &id1, t1, &id2),
            Ordering::Greater
        );
    }

    #[derive(serde::Deserialize)]
    struct SharedVectors {
        tokens: Vec<TokenVector>,
        items: Vec<ItemVector>,
        pages: Vec<PageVector>,
    }

    #[derive(serde::Deserialize)]
    struct TokenVector {
        name: String,
        token: String,
        #[serde(default)]
        canonical: bool,
        cursor: Option<CursorVector>,
    }

    #[derive(serde::Deserialize)]
    struct CursorVector {
        time: chrono::DateTime<chrono::Utc>,
        id: crate::types::SandboxId,
        order: String,
    }

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ItemVector {
        id: crate::types::SandboxId,
        started_at: chrono::DateTime<chrono::Utc>,
    }

    #[derive(serde::Deserialize)]
    struct PageVector {
        name: String,
        order: String,
        limit: Option<u32>,
        after: Option<String>,
        want: Vec<crate::types::SandboxId>,
        next: Option<String>,
    }

    /// The gateway's cluster list runs the same vectors in
    /// services/gateway/internal/cluster_list_test.go.
    #[test]
    fn sandbox_cursors_match_shared_vectors() {
        use crate::types::SandboxId;

        let vectors: SharedVectors =
            serde_json::from_str(include_str!("../testdata/pagination.json")).unwrap();

        for case in vectors.tokens {
            let parsed = PaginationCursor::<SandboxId>::parse(&case.token);
            let Some(want) = case.cursor else {
                assert!(parsed.is_err(), "{}: token accepted", case.name);
                continue;
            };
            let cursor = parsed.unwrap_or_else(|err| panic!("{}: {err}", case.name));
            let want_time = SystemTime::from(want.time);
            assert_eq!(cursor.time(), want_time, "{}", case.name);
            assert_eq!(cursor.value(), &want.id, "{}", case.name);
            assert_eq!(
                cursor.is_descending(),
                want.order == "desc",
                "{}",
                case.name
            );
            if case.canonical {
                let encoded =
                    PaginationCursor::new(want_time, want.id, want.order == "desc").encode();
                assert_eq!(encoded, case.token, "{}", case.name);
            }
        }

        for case in vectors.pages {
            let descending = case.order == "desc";
            // Start cursors match the v2 sandbox list handler.
            let cursor = match case.after.as_deref() {
                Some(token) => PaginationCursor::<SandboxId>::parse(token).unwrap(),
                None if descending => {
                    PaginationCursor::new_descending(SystemTime::now(), SandboxId::max())
                }
                None => PaginationCursor::new_ascending(UNIX_EPOCH, SandboxId::max()),
            };
            let mut items: Vec<_> = vectors
                .items
                .iter()
                .map(|item| (SystemTime::from(item.started_at), item.id))
                .collect();
            items.sort_by(|a, b| PaginationCursor::compare(descending, a.0, &a.1, b.0, &b.1));
            let page = cursor.paginate_sorted(
                items,
                case.limit,
                |item, cursor| {
                    PaginationCursor::compare(
                        descending,
                        item.0,
                        &item.1,
                        cursor.time(),
                        cursor.value(),
                    )
                },
                |item| PaginationCursor::new(item.0, item.1, descending),
            );
            let ids: Vec<_> = page.items.iter().map(|item| item.1).collect();
            assert_eq!(ids, case.want, "{}", case.name);
            assert_eq!(page.next_token, case.next, "{}", case.name);
        }
    }
}
