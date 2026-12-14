//! A short, plain hint for each play line, shown in grey next to "线路 N":
//! who serves it ("阿里", "上海电信") and, where it matters, what to expect
//! ("延迟较高" for HLS, "可能不稳" for P2P nodes).
//!
//! Every platform writes the CDN vendor or the node's region into the stream
//! host, e.g. Huya's `tx.flv.huya.com` (Tencent) or Bilibili's
//! `cn-jsyz-ct-03-90.bilivideo.com` (a Jiangsu Telecom node). Unknown hosts get "".

/// One hint per URL, in the same order ("" when there is nothing useful to say).
pub fn hints(urls: &[String]) -> Vec<String> {
    urls.iter()
        .map(|url| {
            let mut parts: Vec<String> = vec![];
            if let Some(v) = vendor(&host(url)) {
                parts.push(v);
            }
            if protocol(url) == Some("HLS") {
                // HLS arrives in segments: several seconds behind FLV.
                parts.push("延迟较高".into());
            }
            parts.join(" · ")
        })
        .collect()
}

fn host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    host.split(':').next().unwrap_or("").to_ascii_lowercase()
}

fn protocol(url: &str) -> Option<&'static str> {
    let path = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
    if path.ends_with(".m3u8") {
        Some("HLS")
    } else if path.ends_with(".flv") {
        Some("FLV")
    } else {
        None
    }
}

/// CDN vendors by the short codes the platforms use in host names.
fn vendor_code(code: &str) -> Option<&'static str> {
    Some(match code {
        "tx" | "tc" | "tct" | "txc" | "qq" => "腾讯",
        "al" | "ali" | "aliyun" => "阿里",
        // Volcano Engine is ByteDance's cloud.
        "hs" | "huoshan" | "volc" => "字节",
        "hw" | "huawei" => "华为",
        "ws" | "wangsu" => "网宿",
        "bd" | "baidu" => "百度",
        "js" | "ks" | "ksyun" => "金山",
        "akm" | "akamai" => "海外",
        "hy" => "虎牙",
        _ => return None,
    })
}

fn isp(code: &str) -> Option<&'static str> {
    Some(match code {
        "ct" => "电信",
        "cu" => "联通",
        "cm" | "cmcc" => "移动",
        "bgp" => "多线",
        _ => return None,
    })
}

/// Bilibili node names start with a two-letter province code (cn-jsyz = Jiangsu).
/// Ambiguous codes (hb, hn, sx, …) are left out rather than guessed.
fn province(code: &str) -> Option<&'static str> {
    Some(match code {
        "bj" => "北京",
        "tj" => "天津",
        "sh" => "上海",
        "cq" => "重庆",
        "js" => "江苏",
        "zj" => "浙江",
        "ah" => "安徽",
        "fj" => "福建",
        "jx" => "江西",
        "sd" => "山东",
        "gd" => "广东",
        "gx" => "广西",
        "sc" => "四川",
        "gz" => "贵州",
        "yn" => "云南",
        "ln" => "辽宁",
        "jl" => "吉林",
        "hl" => "黑龙江",
        "nm" => "内蒙古",
        "xj" => "新疆",
        "gs" => "甘肃",
        "nx" => "宁夏",
        "qh" => "青海",
        "hi" => "海南",
        _ => return None,
    })
}

/// Douyu's own edge nodes spell the city out (stream-shanghai-ct-…).
fn city(name: &str) -> Option<&'static str> {
    Some(match name {
        "beijing" => "北京",
        "shanghai" => "上海",
        "tianjin" => "天津",
        "chongqing" => "重庆",
        "guangzhou" => "广州",
        "shenzhen" => "深圳",
        "hangzhou" => "杭州",
        "nanjing" => "南京",
        "suzhou" => "苏州",
        "wuhan" => "武汉",
        "chengdu" => "成都",
        "xian" => "西安",
        "changsha" => "长沙",
        "zhengzhou" => "郑州",
        "jinan" => "济南",
        "qingdao" => "青岛",
        "fuzhou" => "福州",
        "xiamen" => "厦门",
        "hefei" => "合肥",
        "shenyang" => "沈阳",
        _ => return None,
    })
}

/// "region + ISP", e.g. "江苏电信"; whichever half is known.
fn place(region: Option<&str>, carrier: Option<&str>) -> Option<String> {
    match (region, carrier) {
        (None, None) => None,
        (r, c) => Some(format!("{}{}", r.unwrap_or(""), c.unwrap_or(""))),
    }
}

fn vendor(host: &str) -> Option<String> {
    let first = host.split('.').next().unwrap_or("");

    // Huya: tx.flv.huya.com, al.hls.huya.com …
    if host.ends_with(".huya.com") {
        return vendor_code(first).map(str::to_string).or_else(|| Some(first.to_ascii_uppercase()));
    }
    // Kuaishou: tx-origin.pull.yximgs.com, ws-origin…
    if host.contains("yximgs.com") || host.contains("kwai") || host.contains("kwimgs") {
        let code = first.split('-').next().unwrap_or("");
        return vendor_code(code).map(str::to_string);
    }
    // Bilibili.
    if host.ends_with("bilivideo.com") || host.ends_with("bilivideo.cn") || host.contains("acgvideo") {
        if host.contains("mcdn.") {
            // Viewers' own boxes relaying the stream (PCDN): cheap but flaky.
            return Some("可能不稳".into());
        }
        if host.contains("gotcha") {
            return Some(if host.contains("ov-gotcha") { "海外" } else { "B站" }.into());
        }
        // cn-jsyz-ct-03-90 → 江苏电信
        let parts: Vec<&str> = first.split('-').collect();
        if parts.len() >= 3 && parts[0] == "cn" {
            return place(province(parts[1].get(..2).unwrap_or("")), isp(parts[2]))
                .or_else(|| Some("B站".into()));
        }
        return None;
    }
    // Douyu: hw1a.douyucdn2.cn, tc-tct…; its own edges: stream-shanghai-ct-….edgesrv.com
    if host.ends_with("edgesrv.com") {
        let parts: Vec<&str> = first.split('-').collect();
        let region = parts.get(1).and_then(|c| city(c));
        let carrier = parts.get(2).and_then(|c| isp(c));
        return Some(place(region, carrier).unwrap_or_else(|| "斗鱼".into()));
    }
    if host.contains("douyucdn") {
        let letters: String = first.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
        let code = first.split('-').last().unwrap_or("");
        return vendor_code(&letters).or_else(|| vendor_code(code)).map(str::to_string);
    }
    // Anything else: well-known vendor domains.
    for (key, name) in [
        ("myqcloud", "腾讯"),
        ("tencent", "腾讯"),
        ("aliyun", "阿里"),
        ("alicdn", "阿里"),
        ("volces", "字节"),
        ("wscdn", "网宿"),
        ("wangsu", "网宿"),
        ("huaweicloud", "华为"),
        ("akamai", "海外"),
    ] {
        if host.contains(key) {
            return Some(name.into());
        }
    }
    None
}

/// Which quality to start a room at: 0 highest (first), 1 middle, 2 lowest.
pub fn preferred_quality(count: usize, pref: i32) -> usize {
    match (count, pref) {
        (0, _) => 0,
        (n, 1) => n / 2,
        (n, 2) => n - 1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_preference() {
        assert_eq!(preferred_quality(0, 2), 0);
        assert_eq!(preferred_quality(4, 0), 0);
        assert_eq!(preferred_quality(4, 1), 2);
        assert_eq!(preferred_quality(4, 2), 3);
    }

    use super::hints;

    fn h(urls: &[&str]) -> Vec<String> {
        hints(&urls.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn huya_vendor_codes() {
        assert_eq!(
            h(&[
                "http://al.flv.huya.com/src/1-a.flv?x=1",
                "http://tx.flv.huya.com/src/1-a.flv",
                "http://hs.flv.huya.com/src/1-a.flv",
            ]),
            ["阿里", "腾讯", "字节"]
        );
    }

    #[test]
    fn douyu_cdn_and_own_edges() {
        assert_eq!(
            h(&[
                "https://hw1a.douyucdn2.cn/live/9263298r_4000.flv",
                "https://stream-shanghai-ct-61-172-246-238.edgesrv.com:443/live/9263298r_4000.flv",
            ]),
            ["华为", "上海电信"]
        );
    }

    #[test]
    fn bilibili_nodes_and_formats() {
        assert_eq!(
            h(&[
                "https://d1--cn-gotcha04.bilivideo.com/live-bvc/1/a.flv",
                "https://cn-jsyz-ct-03-90.bilivideo.com/live-bvc/1/a/index.m3u8",
                "https://xy1x2x3x4xy.mcdn.bilivideo.cn:4483/live-bvc/1/a.flv",
            ]),
            ["B站", "江苏电信 · 延迟较高", "可能不稳"]
        );
    }

    #[test]
    fn douyin_formats_and_kuaishou_vendors() {
        assert_eq!(
            h(&["http://pull-flv-q13.douyincdn.com/a/b.flv", "http://pull-hls-q13.douyincdn.com/a/b.m3u8"]),
            ["", "延迟较高"]
        );
        assert_eq!(h(&["https://tx-origin.pull.yximgs.com/gifshow/a.flv"]), ["腾讯"]);
        assert_eq!(h(&["https://ws-origin.pull.yximgs.com/gifshow/a.flv"]), ["网宿"]);
    }

    #[test]
    fn unknown_hosts_get_no_hint() {
        assert_eq!(h(&["https://a.example.org/x.flv"]), [""]);
    }
}
