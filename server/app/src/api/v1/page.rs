//! cursor pagination for every /v1 list.
//!
//! a list is sorted by a key that is unique per item (the item's own id is always the
//! last part of it). a cursor is the key of the last item a page returned, so the next
//! page starts right after it, even when items were added or removed in between.
//! cursors are opaque to clients: base64url of a small json value.

use super::error::{Code, V1Error};
use axum::http::StatusCode;
use base64::Engine;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use utoipa::IntoParams;

pub const DEFAULT_LIMIT: usize = 20;
pub const MAX_LIMIT: usize = 100;

#[derive(Deserialize, IntoParams, Default)]
#[into_params(parameter_in = Query)]
pub struct PageQuery {
    /// how many items to return, 1 to 100, default 20
    pub limit: Option<usize>,
    /// `next_cursor` from the previous page; leave out for the first page
    pub cursor: Option<String>,
}

/// one page of a list
pub struct Page<T> {
    pub data: Vec<T>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
}

fn encode<K: Serialize>(key: &K) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&("v1", key)).unwrap_or_default())
}

fn decode<K: DeserializeOwned>(cursor: &str) -> Result<K, V1Error> {
    let bad = || V1Error::new(StatusCode::BAD_REQUEST, Code::InvalidCursor, "This cursor is not one pricelab gave out. Start again without a cursor");
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(cursor.trim()).map_err(|_| bad())?;
    let (tag, key): (String, K) = serde_json::from_slice(&raw).map_err(|_| bad())?;
    if tag != "v1" {
        return Err(bad());
    }
    Ok(key)
}

/// one page of `items`, ordered by `key`
pub fn page<T, K>(mut items: Vec<T>, key: impl Fn(&T) -> K, q: &PageQuery) -> Result<Page<T>, V1Error>
where
    K: Serialize + DeserializeOwned + PartialOrd,
{
    let limit = match q.limit {
        None => DEFAULT_LIMIT,
        Some(n) if (1..=MAX_LIMIT).contains(&n) => n,
        Some(_) => return Err(V1Error::bad(format!("limit is 1 to {MAX_LIMIT}"))),
    };
    items.sort_by(|a, b| key(a).partial_cmp(&key(b)).unwrap_or(std::cmp::Ordering::Equal));
    if let Some(c) = q.cursor.as_deref().filter(|c| !c.is_empty()) {
        let after: K = decode(c)?;
        items.retain(|i| key(i) > after);
    }
    let has_more = items.len() > limit;
    items.truncate(limit);
    let next_cursor = if has_more { items.last().map(|i| encode(&key(i))) } else { None };
    Ok(Page { data: items, has_more, next_cursor })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(limit: Option<usize>, cursor: Option<String>) -> PageQuery {
        PageQuery { limit, cursor }
    }

    #[test]
    fn pages_walk_the_whole_list_once_even_when_an_item_is_removed_between_pages() {
        let items: Vec<(i64, String)> = (0..7).map(|i| ((i % 3) as i64, format!("cus_{i}"))).collect();
        let key = |x: &(i64, String)| (x.0, x.1.clone());
        let first = page(items.clone(), key, &q(Some(3), None)).unwrap();
        assert!(first.has_more);
        let mut seen: Vec<String> = first.data.iter().map(|x| x.1.clone()).collect();
        // the first item of the next page goes away before the client asks for it
        let mut fewer = items.clone();
        fewer.retain(|x| x.1 != "cus_4");
        let mut cursor = first.next_cursor;
        while let Some(c) = cursor {
            let p = page(fewer.clone(), key, &q(Some(3), Some(c))).unwrap();
            seen.extend(p.data.iter().map(|x| x.1.clone()));
            cursor = p.next_cursor;
        }
        let mut want: Vec<String> = fewer.iter().map(|x| x.1.clone()).collect();
        want.sort();
        let mut got = seen.clone();
        got.sort();
        got.dedup();
        assert_eq!(got.len(), seen.len(), "no item is returned twice");
        assert_eq!(got, want);
    }

    #[test]
    fn a_cursor_that_is_not_ours_and_a_limit_out_of_range_are_refused() {
        let items = vec![1i64, 2, 3];
        let e = page(items.clone(), |x| *x, &q(None, Some("not-a-cursor".into()))).err().unwrap();
        assert_eq!(e.code, Code::InvalidCursor);
        let e = page(items.clone(), |x| *x, &q(Some(0), None)).err().unwrap();
        assert_eq!(e.code, Code::BadRequest);
        assert!(page(items, |x| *x, &q(Some(101), None)).is_err());
    }
}
