use pinyin::ToPinyin;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SearchMatch {
    Exact,
    Title,
    Similar,
    Other,
}

pub(crate) struct TitleSearch {
    text: String,
    chars: Vec<char>,
}

fn normalize(title: &str) -> String {
    title
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

impl TitleSearch {
    pub(crate) fn new(query: &str) -> Self {
        let text = normalize(query);
        let chars = text.chars().collect();
        Self { text, chars }
    }

    /// 两端各取一段。短中文片名只取一个字，以便找到中间有错字的结果。
    pub(crate) fn fragments(&self) -> Vec<String> {
        let len = self.chars.len();
        let chinese = self.chars.iter().any(|c| c.to_pinyin().is_some());
        let min_len = if chinese { 3 } else { 4 };
        if !(min_len..=32).contains(&len) {
            return Vec::new();
        }
        let width = if chinese {
            (len / 2 - 1).clamp(1, 3)
        } else {
            (len / 2).min(4)
        };
        let first = self.chars[..width].iter().collect();
        let last = self.chars[len - width..].iter().collect();
        if first == last {
            vec![first]
        } else {
            vec![first, last]
        }
    }

    pub(crate) fn rank(&self, title: &str) -> SearchMatch {
        let text = normalize(title);
        if self.text.is_empty() {
            return SearchMatch::Other;
        }
        if text == self.text {
            return SearchMatch::Exact;
        }
        if text.contains(&self.text) {
            return SearchMatch::Title;
        }
        let len = self.chars.len();
        if !(3..=32).contains(&len) {
            return SearchMatch::Other;
        }
        let chars: Vec<char> = text.chars().collect();
        let close_sound = chars.len() <= len + 4
            && chars.windows(len).any(|part| similar_pronunciation(&self.chars, part));
        if close_sound || (len >= 4 && one_edit(&self.chars, &chars)) {
            return SearchMatch::Similar;
        }
        SearchMatch::Other
    }
}

fn similar_pronunciation(a: &[char], b: &[char]) -> bool {
    let mut near = false;
    for (&left, &right) in a.iter().zip(b) {
        if left == right {
            continue;
        }
        let (Some(left), Some(right)) = (left.to_pinyin(), right.to_pinyin()) else {
            return false;
        };
        let (left, right) = (left.plain(), right.plain());
        if left != right {
            // 容许一个音节的前后鼻音误写，例如「锦 jin」与「景 jing」。
            let same_final = left
                .strip_suffix("ng")
                .is_some_and(|p| right.strip_suffix('n') == Some(p))
                || right
                    .strip_suffix("ng")
                    .is_some_and(|p| left.strip_suffix('n') == Some(p));
            if near || !same_final {
                return false;
            }
            near = true;
        }
    }
    true
}

fn one_edit(a: &[char], b: &[char]) -> bool {
    if a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[prefix..], &b[prefix..]);
    match a.len().cmp(&b.len()) {
        std::cmp::Ordering::Less => a == &b[1..],
        std::cmp::Ordering::Greater => &a[1..] == b,
        std::cmp::Ordering::Equal => {
            (!a.is_empty() && a[1..] == b[1..])
                || (a.len() >= 2 && a[0] == b[1] && a[1] == b[0] && a[2..] == b[2..])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SearchMatch::*, TitleSearch};

    #[test]
    fn chinese_titles_rank_by_exact_keyword_and_sound() {
        let search = TitleSearch::new("良辰美景");
        assert_eq!(search.fragments(), ["良", "景"]);
        assert_eq!(search.rank("良辰 美景"), Exact);
        assert_eq!(search.rank("良辰美景好时光"), Title);
        assert_eq!(search.rank("良陈美锦"), Similar);
        assert_eq!(search.rank("良辰好梦"), Other);
        assert_eq!(TitleSearch::new("甄环传").rank("甄嬛传"), Similar);
        assert_eq!(TitleSearch::new("甄环传").rank("后宫甄嬛传"), Similar);
        assert!(TitleSearch::new("良辰").fragments().is_empty());
    }

    #[test]
    fn single_edit_covers_missing_extra_and_swapped_letters() {
        assert_eq!(
            TitleSearch::new("Intrstellar").rank("Interstellar"),
            Similar
        );
        assert_eq!(
            TitleSearch::new("Interstelllar").rank("Interstellar"),
            Similar
        );
        assert_eq!(
            TitleSearch::new("Interstellra").rank("Interstellar"),
            Similar
        );
        assert_eq!(
            TitleSearch::new("Interstellor").rank("Interstellar"),
            Similar
        );
        assert_eq!(TitleSearch::new("Interstxxar").rank("Interstellar"), Other);
    }
}
