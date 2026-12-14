//! The block list for danmaku: keywords (plain, any case, or /regex/) and
//! user names, as set in 屏蔽词.

/// Danmaku filter built from the keyword and user lists.
#[derive(Default)]
pub struct Shield {
    words: Vec<Matcher>,
    users: std::collections::HashSet<String>,
}

enum Matcher {
    Plain(String),
    Re(regex::Regex),
}

impl Shield {
    pub fn build(words: &[String], users: &[String]) -> Shield {
        let words = words
            .iter()
            .filter_map(|w| match w.strip_prefix('/').and_then(|r| r.strip_suffix('/')) {
                Some(re) if !re.is_empty() => regex::Regex::new(re).ok().map(Matcher::Re),
                _ => Some(Matcher::Plain(w.to_lowercase())),
            })
            .collect();
        Shield { words, users: users.iter().cloned().collect() }
    }

    pub fn blocks(&self, user: &str, text: &str) -> bool {
        if self.users.contains(user) {
            return true;
        }
        if self.words.is_empty() {
            return false;
        }
        let lower = text.to_lowercase();
        self.words.iter().any(|m| match m {
            Matcher::Plain(w) => lower.contains(w.as_str()),
            Matcher::Re(re) => re.is_match(text),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shield_matches_words_regex_and_users() {
        let s = Shield::build(
            &["广告".into(), "/\\d{6,}/".into(), "ABC".into()],
            &["spammer".into()],
        );
        assert!(s.blocks("a", "看广告了"));
        assert!(s.blocks("a", "加群 1234567"));
        assert!(!s.blocks("a", "12345"));
        assert!(s.blocks("a", "abc 大小写不敏感"));
        assert!(s.blocks("spammer", "正常内容"));
        assert!(!s.blocks("someone", "正常内容"));
    }
}
