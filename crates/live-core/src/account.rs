//! Asks each platform whether a saved login still works.

use anyhow::{bail, Result};
use serde_json::Value;

use crate::http::{self, JsonExt, DEFAULT_UA};
use crate::sites::{bilibili, douyu};

/// What a platform said about a saved login. Anything it did not say
/// clearly (no network, rate limits, a changed reply) is an error, and the
/// login is kept as it was.
pub enum Check {
    /// Still works. `cookie` is set when the login had to be renewed.
    Valid { name: String, face: String, uid: i64, cookie: Option<String> },
    Expired,
}

pub async fn check(site: &str, cookie: &str) -> Result<Check> {
    match site {
        "bilibili" => Ok(match bilibili::login::account(cookie).await? {
            Some(a) => Check::Valid { name: a.name, face: a.face, uid: a.uid, cookie: None },
            None => Check::Expired,
        }),
        "douyu" => douyu_check(cookie).await,
        "douyin" => douyin_check(cookie).await,
        "kuaishou" => kuaishou_check(cookie).await,
        _ => bail!("unknown site {site}"),
    }
}

/// Douyu's play cookie carries its own expiry; past it, the renewal token
/// either buys a fresh one or the login is gone.
async fn douyu_check(cookie: &str) -> Result<Check> {
    use douyu::login::*;
    let valid = |c: &str, renewed: bool| Check::Valid {
        name: nickname(c),
        face: String::new(),
        uid: 0,
        cookie: renewed.then(|| c.to_string()),
    };
    if !is_cookie_expired(cookie) {
        return Ok(valid(cookie, false));
    }
    let (ltp0, did) = (cookie_value(cookie, "LTP0"), cookie_value(cookie, "dy_did"));
    if ltp0.is_empty() || did.is_empty() {
        return Ok(Check::Expired);
    }
    match refresh_play_cookie(&did, &ltp0).await {
        Ok(fresh) => Ok(valid(&with_renewal(&fresh, &did, &ltp0), true)),
        Err(e) if e.is::<LoginExpired>() => Ok(Check::Expired),
        Err(e) => Err(e),
    }
}

// The passport account page answers "用户不存在" for logins made by
// scanning the code, so the web page's own profile call is asked instead.
async fn douyin_check(cookie: &str) -> Result<Check> {
    douyin_reply(&crate::sites::douyin::profile_self(cookie).await?)
}

fn douyin_reply(v: &Value) -> Result<Check> {
    let user = &v["user"];
    match v.i64_of("status_code") {
        0 if user.is_object() => {
            let face = user["avatar_thumb"]["url_list"][0].as_str().unwrap_or_default().to_string();
            Ok(Check::Valid { name: user.str_of("nickname"), face, uid: 0, cookie: None })
        }
        // 8: not logged in ("用户未登录").
        8 => Ok(Check::Expired),
        _ => bail!("抖音没有说清登录状态：{}", v.str_of("status_msg")),
    }
}

async fn kuaishou_check(cookie: &str) -> Result<Check> {
    let v = http::get_json(
        http::client()
            .post("https://live.kuaishou.com/live_api/baseuser/userinfo")
            .header("user-agent", DEFAULT_UA)
            .header("referer", "https://live.kuaishou.com/")
            .header("content-type", "application/json")
            .header("cookie", cookie)
            .body("{}"),
    )
    .await?;
    kuaishou_reply(&v)
}

fn kuaishou_reply(v: &Value) -> Result<Check> {
    let data = &v["data"];
    let owner = &data["ownerInfo"];
    match data["kshellBalance"].i64_of("result") {
        1 => {
            let name = [owner.str_of("user_name"), owner.str_of("name")].into_iter().find(|s| !s.is_empty());
            let face = [owner.str_of("headurl"), owner.str_of("avatar")].into_iter().find(|s| !s.is_empty());
            Ok(Check::Valid { name: name.unwrap_or_default(), face: face.unwrap_or_default(), uid: 0, cookie: None })
        }
        // 6001: "当前登录失效".
        6001 => Ok(Check::Expired),
        n => bail!("快手没有说清登录状态（{n}）"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn replies() {
        let out = json!({"status_code":8,"status_msg":"用户未登录","user":null});
        assert!(matches!(douyin_reply(&out).unwrap(), Check::Expired));
        let ok = json!({"status_code":0,"user":{"nickname":"小明","avatar_thumb":{"url_list":["https://a/b.jpg"]}}});
        assert!(matches!(douyin_reply(&ok).unwrap(), Check::Valid { name, face, .. } if name == "小明" && face == "https://a/b.jpg"));
        assert!(douyin_reply(&json!({"status_code":5,"status_msg":"x"})).is_err());

        let out = json!({"data":{"ownerInfo":{},"kshellBalance":{"result":6001}}});
        assert!(matches!(kuaishou_reply(&out).unwrap(), Check::Expired));
        let ok = json!({"data":{"ownerInfo":{"user_name":"阿花"},"kshellBalance":{"result":1}}});
        assert!(matches!(kuaishou_reply(&ok).unwrap(), Check::Valid { name, .. } if name == "阿花"));
        assert!(kuaishou_reply(&json!({"result":2})).is_err());
    }
}
