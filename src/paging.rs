// Lazy cursor paging with a hard cap on requests per scan. Pure: no host
// imports.
//
// A scan follows its cursor until it runs out, and every request counts
// toward `max_pages`. A scan of several streams (e.g. one per resource type)
// moves to the next with `next_stream`, keeping the request count.

use crate::expression::MAX_RESULTS;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
    // fetch a page, passing this cursor (None for the first page)
    Fetch(Option<String>),
    // no more pages
    Exhausted,
    // `max_pages` requests were already made in this scan
    Capped,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Pager {
    max_pages: u32,
    pages: u32,
    started: bool,
    cursor: Option<String>,
}

impl Pager {
    pub(crate) fn new(max_pages: u32) -> Self {
        Self {
            max_pages,
            ..Default::default()
        }
    }

    // reset for a new scan (begin_scan / re_scan)
    pub(crate) fn reset(&mut self) {
        *self = Self::new(self.max_pages);
    }

    // start the next stream of a multi-stream scan from its first page
    pub(crate) fn next_stream(&mut self) {
        self.started = false;
        self.cursor = None;
    }

    pub(crate) fn pages(&self) -> u32 {
        self.pages
    }

    pub(crate) fn next(&self) -> Step {
        if self.started && self.cursor.is_none() {
            Step::Exhausted
        } else if self.pages >= self.max_pages {
            Step::Capped
        } else {
            Step::Fetch(self.cursor.clone())
        }
    }

    // record a fetched page and its `next_cursor`
    pub(crate) fn fetched(&mut self, next_cursor: Option<String>) {
        self.pages += 1;
        self.started = true;
        self.cursor = next_cursor.filter(|c| !c.is_empty());
    }
}

// Page size for a search request. The first page is sized to the query's
// `limit + offset` so `select ... limit 3` costs one small request; later
// pages (only fetched if Postgres keeps pulling rows, e.g. because a local
// filter or join discarded some) use the maximum to save requests.
pub(crate) fn page_size(limit: Option<(i64, i64)>, first_page: bool) -> u32 {
    match limit {
        Some((count, offset)) if first_page => {
            let wanted = count.saturating_add(offset.max(0));
            wanted.clamp(1, MAX_RESULTS as i64) as u32
        }
        _ => MAX_RESULTS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_cursor_until_exhausted() {
        let mut p = Pager::new(20);
        assert_eq!(p.next(), Step::Fetch(None));
        p.fetched(Some("c1".into()));
        assert_eq!(p.next(), Step::Fetch(Some("c1".into())));
        p.fetched(None);
        assert_eq!(p.next(), Step::Exhausted);
        assert_eq!(p.pages(), 2);
    }

    #[test]
    fn empty_cursor_ends_stream() {
        let mut p = Pager::new(20);
        p.fetched(Some(String::new()));
        assert_eq!(p.next(), Step::Exhausted);
    }

    #[test]
    fn caps_at_max_pages() {
        let mut p = Pager::new(2);
        p.fetched(Some("c1".into()));
        p.fetched(Some("c2".into()));
        assert_eq!(p.next(), Step::Capped);
    }

    #[test]
    fn single_page_never_capped() {
        let mut p = Pager::new(1);
        p.fetched(None);
        assert_eq!(p.next(), Step::Exhausted);
    }

    #[test]
    fn reset_clears_count_and_cursor() {
        let mut p = Pager::new(1);
        p.fetched(Some("c".into()));
        assert_eq!(p.next(), Step::Capped);
        p.reset();
        assert_eq!(p.next(), Step::Fetch(None));
        assert_eq!(p.pages(), 0);
    }

    #[test]
    fn next_stream_restarts_cursor_but_keeps_count() {
        let mut p = Pager::new(3);
        p.fetched(None);
        assert_eq!(p.next(), Step::Exhausted);
        p.next_stream();
        assert_eq!(p.next(), Step::Fetch(None));
        p.fetched(Some("c".into()));
        p.fetched(None);
        p.next_stream();
        assert_eq!(p.next(), Step::Capped);
    }

    #[test]
    fn page_sizes() {
        assert_eq!(page_size(None, true), 500);
        assert_eq!(page_size(Some((3, 0)), true), 3);
        assert_eq!(page_size(Some((3, 2)), true), 5);
        assert_eq!(page_size(Some((3, 0)), false), 500);
        assert_eq!(page_size(Some((10_000, 0)), true), 500);
        assert_eq!(page_size(Some((0, 0)), true), 1);
        assert_eq!(page_size(Some((i64::MAX, 5)), true), 500);
    }
}
