//! Small formatting rules both apps' screens share.

use slint::Color;

/// The short Chinese name of a site id ("huya" → "虎牙").
pub fn short_name(id: &str) -> &'static str {
    match id {
        "huya" => "虎牙",
        "douyu" => "斗鱼",
        "bilibili" => "B站",
        "douyin" => "抖音",
        "kuaishou" => "快手",
        "iptv" => "电视",
        _ => "其他",
    }
}

/// Avatar placeholder colours, picked per name.
const TINTS: [u32; 8] = [0xE2A27E, 0x97B6D6, 0xB9ABDD, 0xA4CCB0, 0xDFC27A, 0xDE9CA4, 0x8FC5C8, 0xC9B597];

pub fn tint_for(key: &str) -> Color {
    let h = key.bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    let c = TINTS[(h as usize) % TINTS.len()];
    Color::from_rgb_u8((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// Which of the six chat name colours a user gets (stable per name). FNV-1a,
/// scaled by its high bits: a plain ×31 hash taken mod 6 gave most Chinese
/// names the same colour.
pub fn name_hue(name: &str) -> i32 {
    let h = name.bytes().fold(0x811C_9DC5u32, |a, b| (a ^ b as u32).wrapping_mul(0x0100_0193));
    ((h as u64 * 6) >> 32) as i32
}

/// Viewer counts as people say them: 9800, 1.2万, 3亿.
pub fn format_online(n: i64) -> String {
    match n {
        n if n >= 100_000_000 => trim_zero(format!("{:.1}", n as f64 / 1e8)) + "亿",
        n if n >= 10_000 => trim_zero(format!("{:.1}", n as f64 / 1e4)) + "万",
        n if n > 0 => n.to_string(),
        _ => String::new(),
    }
}

fn trim_zero(s: String) -> String {
    s.strip_suffix(".0").map(str::to_owned).unwrap_or(s)
}

/// What counts as "the same words" for merging: no spaces or case, and any
/// run of one character cut to two, so ？？？ and ？？？？？, 666 and 6666,
/// 哈哈哈 and 哈哈哈哈哈 are one line.
pub fn merge_key(text: &str) -> String {
    let mut out = String::new();
    let (mut last, mut run) = (None, 0);
    for c in text.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase) {
        if Some(c) == last {
            run += 1;
        } else {
            last = Some(c);
            run = 1;
        }
        if run <= 2 {
            out.push(c);
        }
    }
    // Map full- and half-width question and exclamation marks together.
    out.replace('?', "？").replace('!', "！")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_names_get_different_colours() {
        let names = ["岚藏", "神也闲云野鹤", "忠州入秦庭", "羡慕私了", "盘盘", "小明", "路君", "星空-1", "小懒猫", "同类丶"];
        let hues: std::collections::HashSet<i32> = names.iter().map(|n| name_hue(n)).collect();
        assert!(hues.len() >= 4, "only {} colours for {} names", hues.len(), names.len());
        assert!(hues.iter().all(|h| (0..6).contains(h)));
        assert_eq!(name_hue("岚藏"), name_hue("岚藏"));
    }

    #[test]
    fn repeats_share_a_key() {
        assert_eq!(merge_key("？？？"), merge_key("？？？？？"));
        assert_eq!(merge_key("???"), merge_key("？？？？"));
        assert_eq!(merge_key("666"), merge_key("6666666"));
        assert_eq!(merge_key("哈哈哈"), merge_key("哈 哈哈哈哈"));
        assert_ne!(merge_key("666"), merge_key("66 6 7"));
        assert_ne!(merge_key("黑豹赢了"), merge_key("黑豹输了"));
    }
}
