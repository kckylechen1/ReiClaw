//! Which links the agent was shown, as opposed to links it composed.
//!
//! A page can tell the agent to open `https://host/?note=<something private>`.
//! That request leaks by itself, whatever the reply says. A link in the message
//! that started the turn, a search result or an opened page was written before
//! the agent could add anything to it. Any other link needs the owner's approval.

use parking_lot::Mutex;
use regex::Regex;
use reqwest::Url;
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, LazyLock};

const MAX_LINKS: usize = 4096;
const MAX_LINKS_PER_PAGE: usize = 512;
const MAX_LINK_BYTES: usize = 2048;

/// Links shown to one agent, shared by its search and fetch tools.
#[derive(Clone, Default)]
pub struct SeenLinks(Arc<Mutex<Seen>>);

#[derive(Default)]
struct Seen {
    known: HashSet<String>,
    order: VecDeque<String>,
}

impl SeenLinks {
    pub(crate) fn contains(&self, url: &str) -> bool {
        normalize(url).is_some_and(|url| self.0.lock().known.contains(&url))
    }

    /// Remember a link the owner approved, or one that was already admitted.
    pub(crate) fn add(&self, url: &str) {
        self.extend(normalize(url));
    }

    /// `text` came from outside, so every link in it was shown to the agent.
    pub(crate) fn add_text(&self, text: &str) {
        self.extend(links_in(text).take(MAX_LINKS_PER_PAGE));
    }

    /// A fetched page: its text links and the targets of its anchors.
    pub(crate) fn add_page(&self, base: &str, body: &str) {
        static HREF: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"(?i)\bhref\s*=\s*(?:"([^"]*)"|'([^']*)')"#).expect("href pattern")
        });
        if let Ok(base) = Url::parse(base) {
            self.extend(
                HREF.captures_iter(body)
                    .filter_map(|found| found.get(1).or_else(|| found.get(2)))
                    .filter_map(|href| base.join(&href.as_str().trim().replace("&amp;", "&")).ok())
                    .filter_map(|url| normalize(url.as_str()))
                    .take(MAX_LINKS_PER_PAGE),
            );
        }
        self.add_text(body);
    }

    fn extend(&self, links: impl IntoIterator<Item = String>) {
        let mut seen = self.0.lock();
        for link in links {
            if seen.known.insert(link.clone()) {
                seen.order.push_back(link);
            }
            if seen.order.len() > MAX_LINKS
                && let Some(oldest) = seen.order.pop_front()
            {
                seen.known.remove(&oldest);
            }
        }
    }
}

/// True when `message` names `url`, with or without a scheme.
pub(crate) fn message_names(message: &str, url: &str) -> bool {
    let Some(wanted) = normalize(url) else {
        return false;
    };
    links_in(message).any(|link| link == wanted)
        || chunks(message)
            .flat_map(readings)
            .map(trim_prose)
            .filter(|run| run.contains('.') && !run.contains("://"))
            .filter_map(|run| normalize(&format!("https://{run}")))
            .any(|link| link == wanted)
}

/// One spelling per address. The fragment never leaves the machine.
fn normalize(raw: &str) -> Option<String> {
    let mut url = Url::parse(raw.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.as_str().len() > MAX_LINK_BYTES
    {
        return None;
    }
    url.set_fragment(None);
    Some(url.into())
}

/// Text between spaces, quotes and Chinese punctuation.
fn chunks(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| {
        c.is_whitespace()
            || c.is_control()
            || "<>\"`\\，。、；：！？（）《》「」『』【】“”‘’".contains(c)
    })
}

/// Chinese or Japanese next to a link may be prose or part of the path, so both
/// readings count. The agent wrote neither.
fn readings(chunk: &str) -> impl Iterator<Item = &str> {
    let cjk = |c: char| matches!(c, '\u{2e80}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{ff00}'..='\u{ffef}' | '\u{20000}'..='\u{3ffff}');
    chunk.split(cjk).chain(chunk.contains(cjk).then_some(chunk))
}

/// Drop punctuation that belongs to the sentence, but keep a closing bracket
/// that the address itself opened.
fn trim_prose(run: &str) -> &str {
    // Counted once: a page may end a link with any number of brackets.
    let extra = |open, close| {
        run.matches(close)
            .count()
            .saturating_sub(run.matches(open).count())
    };
    let (mut round, mut square) = (extra('(', ')'), extra('[', ']'));
    run.trim_end_matches(|c| match c {
        '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '*' => true,
        ')' if round > 0 => {
            round -= 1;
            true
        }
        ']' if square > 0 => {
            square -= 1;
            true
        }
        _ => false,
    })
}

fn links_in(text: &str) -> impl Iterator<Item = String> + '_ {
    chunks(text).flat_map(readings).filter_map(|run| {
        let start = run.find("https://").or_else(|| run.find("http://"))?;
        normalize(trim_prose(&run[start..]))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_from_the_owner_is_recognized_however_it_is_written() {
        for message in [
            "看看https://example.com/a?b=1这个页面",
            "Read https://example.com/a?b=1.",
            "[page](https://example.com/a?b=1)",
            "example.com/a?b=1 怎么样",
            "https://example.com/a?b=1#part",
        ] {
            assert!(
                message_names(message, "https://example.com/a?b=1"),
                "{message}"
            );
        }
        for (message, url) in [
            (
                "[Foo](https://example.com/wiki/Foo_(bar)).",
                "https://example.com/wiki/Foo_(bar)",
            ),
            (
                "读https://example.com/wiki/中文，谢谢",
                "https://example.com/wiki/%E4%B8%AD%E6%96%87",
            ),
            ("example.com/café 好吗", "https://example.com/caf%C3%A9"),
        ] {
            assert!(message_names(message, url), "{message}");
        }
        for (message, url) in [
            (
                "看看 https://example.com/a",
                "https://example.com/a?note=secret",
            ),
            ("看看 https://example.com/a", "https://example.com/"),
            (
                "看看 https://example.com/a",
                "https://example.com.evil.test/a",
            ),
            (
                "看看 https://example.com/a",
                "https://user:pw@example.com/a",
            ),
            ("https://example.com/café", "https://example.com/caf"),
            ("没有链接", "https://example.com/a"),
        ] {
            assert!(!message_names(message, url), "{message} {url}");
        }
    }

    #[test]
    fn a_page_shows_its_links_and_nothing_built_from_them() {
        let links = SeenLinks::default();
        links.add_page(
            "https://example.com/docs/index.html",
            r#"<a href="guide.html?a=1&amp;b=2">x</a> <a HREF='/top'>y</a> see https://other.test/z."#,
        );
        for url in [
            "https://example.com/docs/guide.html?a=1&b=2",
            "https://example.com/top#here",
            "https://other.test/z",
        ] {
            assert!(links.contains(url), "{url}");
        }
        for url in ["https://example.com/top?note=secret", "https://other.test/"] {
            assert!(!links.contains(url), "{url}");
        }
    }

    #[test]
    fn a_long_run_of_brackets_is_trimmed_in_one_pass() {
        let page = format!("https://example.com/a{}", ")".repeat(500_000));
        let started = std::time::Instant::now();
        assert_eq!(
            links_in(&page).collect::<Vec<_>>(),
            ["https://example.com/a"]
        );
        // Counting again for every bracket takes minutes.
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn the_oldest_links_are_forgotten_first() {
        let links = SeenLinks::default();
        for index in 0..=MAX_LINKS {
            links.add(&format!("https://example.com/{index}"));
        }
        assert!(!links.contains("https://example.com/0"));
        assert!(links.contains(&format!("https://example.com/{MAX_LINKS}")));
        assert_eq!(links.0.lock().known.len(), MAX_LINKS);
    }
}
