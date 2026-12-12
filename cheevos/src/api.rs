//! RetroAchievements' Connect API (rcheevos's src/api): the requests, as the form a POST to
//! dorequest.php carries, and their answers read from JSON. The program that owns the account sends
//! them; nothing here touches the
//! network. Every request names the client with a user agent (USER_AGENT's form), which
//! RetroAchievements asks of every emulator.

use crate::json::{self, Value};
use crate::md5::Md5;

/// Where every request goes.
pub const URL: &str = "https://retroachievements.org/dorequest.php";

/// Achievement ids from this one up are the server's warnings (an emulator it does not know, a game
/// with no set yet): shown, never sent (rcheevos's RC_CLIENT_ACHIEVEMENT_WARNING_ID).
pub const WARNING_ID: u32 = 101000001;

/// The form of a request's body, its values percent-encoded.
pub fn form(pairs: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (i, (name, value)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        out.push_str(name);
        out.push('=');
        for b in value.bytes() {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

/// Logging in with the player's password, which only this request carries; the answer has the token
/// every other request is made with.
pub fn login_password(user: &str, password: &str) -> String {
    form(&[("r", "login2"), ("u", user), ("p", password)])
}

pub fn login_token(user: &str, token: &str) -> String {
    form(&[("r", "login2"), ("u", user), ("t", token)])
}

/// A hash's game and its achievement sets (achievementsets, as rcheevos asks it).
pub fn sets(user: &str, token: &str, hash: &str) -> String {
    form(&[("r", "achievementsets"), ("u", user), ("t", token), ("m", hash), ("v", "2")])
}

/// A game's session begun, which answers with the player's unlocks in it.
pub fn start_session(user: &str, token: &str, game: u32, hash: &str, hardcore: bool) -> String {
    let game = game.to_string();
    form(&[("r", "startsession"), ("u", user), ("t", token), ("g", &game), ("h", if hardcore { "1" } else { "0" }), ("m", hash)])
}

/// The achievements the player has unlocked in a game, without beginning a session.
pub fn unlocks(user: &str, token: &str, game: u32, hardcore: bool) -> String {
    let game = game.to_string();
    form(&[("r", "unlocks"), ("u", user), ("t", token), ("g", &game), ("h", if hardcore { "1" } else { "0" })])
}

/// An unlock, signed as the server checks it; ago is how many seconds ago it happened, for one sent
/// later from the queue (0 for one sent at once).
pub fn award(user: &str, token: &str, achievement: u32, hardcore: bool, hash: &str, ago: u64) -> String {
    let (id, h, ago_text) = (achievement.to_string(), if hardcore { "1" } else { "0" }, ago.to_string());
    let mut md5 = Md5::new();
    md5.update(id.as_bytes());
    md5.update(user.as_bytes());
    md5.update(h.as_bytes());
    if ago > 0 {
        md5.update(id.as_bytes());
        md5.update(ago_text.as_bytes());
    }
    let signature = md5.hex();
    let mut pairs = vec![("r", "awardachievement"), ("u", user), ("t", token), ("a", &id[..]), ("h", h)];
    if !hash.is_empty() {
        pairs.push(("m", hash));
    }
    if ago > 0 {
        pairs.push(("o", &ago_text));
    }
    pairs.push(("v", &signature));
    form(&pairs)
}

/// What a failed request's answer says, as RetroAchievements words it.
#[derive(Clone, Debug, PartialEq)]
pub struct Refused {
    pub error: String,
    /// The API's code for it (invalid_credentials, expired_token, ...), when there is one.
    pub code: String,
    /// False for a reply that was not the API's answer at all (a proxy's page or its JSON, a framework's
    /// rate limit, an empty or cut body, an answer of another shape): it says nothing of the request, so
    /// whoever sent it keeps what it had and asks again later. True for the API's own "no".
    pub answered: bool,
}

impl Refused {
    fn not_an_answer(why: String) -> Refused {
        Refused { error: why, code: String::new(), answered: false }
    }
}

/// A reply's JSON and whether the API says it went through. Only a body that carries Success as true or
/// false is the API's, and a false with a reason (its Error or Code): anything else is not an answer, and
/// counts as neither a yes nor a no.
fn reply(text: &str) -> Result<(Value, bool), Refused> {
    let v = json::parse(text).and_then(|v| match v.get("Success") {
        Value::Bool(true) => Some((v, true)),
        Value::Bool(false) if v.get("Error").str().is_some() || v.get("Code").str().is_some() => Some((v, false)),
        _ => None,
    });
    v.ok_or_else(|| Refused::not_an_answer("not an answer of the API".to_owned()))
}

/// What the API said when it refused.
fn refusal(v: &Value) -> Refused {
    let error = v.get("Error").str().unwrap_or("refused").to_owned();
    Refused { error, code: v.get("Code").str().unwrap_or("").to_owned(), answered: true }
}

/// An answer's JSON, or why the request failed: the server's own error, or a reply that is not the
/// API's answer.
fn answer(text: &str) -> Result<Value, Refused> {
    match reply(text)? {
        (v, true) => Ok(v),
        (v, false) => Err(refusal(&v)),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Login {
    pub user: String,
    pub token: String,
    pub score: u32,
    pub softcore_score: u32,
}

pub fn login(text: &str) -> Result<Login, Refused> {
    let v = answer(text)?;
    Ok(Login {
        user: v.get("User").str().unwrap_or("").to_owned(),
        token: v.get("Token").str().unwrap_or("").to_owned(),
        score: v.get("Score").u32().unwrap_or(0),
        softcore_score: v.get("SoftcoreScore").u32().unwrap_or(0),
    })
}

/// An achievement of a set.
#[derive(Clone, Debug, PartialEq)]
pub struct Achievement {
    pub id: u32,
    pub title: String,
    pub description: String,
    pub points: u32,
    /// What unlocks it, in the runtime's language (rcheevos's memaddr).
    pub memaddr: String,
    /// Promoted to the core set (flags 3); one that is not (5) cannot be unlocked on the server.
    pub promoted: bool,
    /// Its badge's name on media.retroachievements.org (Badge/NAME.png).
    pub badge: String,
    /// progression, win_condition, missable, or none.
    pub kind: String,
}

impl Achievement {
    /// One of the server's warnings rather than the game's.
    pub fn warning(&self) -> bool {
        self.id >= WARNING_ID
    }
}

/// A hash's game with its sets' achievements, the core set's first.
#[derive(Clone, Debug, PartialEq)]
pub struct Game {
    pub id: u32,
    pub title: String,
    pub console: u32,
    pub icon: String,
    pub achievements: Vec<Achievement>,
    /// What the server warns of (an emulator it does not know).
    pub warning: String,
}

/// An achievementsets answer. A hash RetroAchievements does not know (its not_found, "Unknown game.")
/// is game 0, as rc_client takes it; a dump of a version it does not support is a game of its own with only
/// the server's warning.
pub fn game(text: &str) -> Result<Game, Refused> {
    let v = match answer(text) {
        Err(r) if r.answered && r.code == "not_found" => {
            return Ok(Game { id: 0, title: String::new(), console: 0, icon: String::new(), achievements: Vec::new(), warning: r.error });
        }
        other => other?,
    };
    // A success of this request names the game (rcheevos asks for it); one without is not its answer, and
    // must not pass for a hash with no set.
    let Some(id) = v.get("GameId").u32() else {
        return Err(Refused::not_an_answer("not an answer of the API: it names no game".to_owned()));
    };
    let mut achievements = Vec::new();
    for set in v.get("Sets").array() {
        for a in set.get("Achievements").array() {
            achievements.push(Achievement {
                id: a.get("ID").u32().unwrap_or(0),
                title: a.get("Title").str().unwrap_or("").to_owned(),
                description: a.get("Description").str().unwrap_or("").to_owned(),
                points: a.get("Points").u32().unwrap_or(0),
                memaddr: a.get("MemAddr").str().unwrap_or("").to_owned(),
                promoted: a.get("Flags").u32() == Some(3),
                badge: a.get("BadgeName").str().unwrap_or("").to_owned(),
                kind: a.get("Type").str().unwrap_or("").to_owned(),
            });
        }
    }
    Ok(Game {
        id,
        title: v.get("Title").str().unwrap_or("").to_owned(),
        console: v.get("ConsoleId").u32().unwrap_or(0),
        icon: v.get("ImageIconUrl").str().unwrap_or("").to_owned(),
        achievements,
        warning: v.get("Warning").str().unwrap_or("").to_owned(),
    })
}

/// A session's answer: the achievements the player has unlocked, each with when (Unix seconds).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    pub softcore: Vec<(u32, i64)>,
    pub hardcore: Vec<(u32, i64)>,
    pub server_now: i64,
}

pub fn session(text: &str) -> Result<Session, Refused> {
    let v = answer(text)?;
    let unlocks = |name: &str| v.get(name).array().iter().filter_map(|u| Some((u.get("ID").u32()?, u.get("When").i64()?))).collect();
    Ok(Session { softcore: unlocks("Unlocks"), hardcore: unlocks("HardcoreUnlocks"), server_now: v.get("ServerNow").i64().unwrap_or(0) })
}

/// An unlocks answer: the achievements' ids.
pub fn user_unlocks(text: &str) -> Result<Vec<u32>, Refused> {
    let v = answer(text)?;
    // A list is what the answer is; without one, "none unlocked" would wipe what the player has.
    if !matches!(v.get("UserUnlocks"), Value::Array(_)) {
        return Err(Refused::not_an_answer("not an answer of the API: it has no list of unlocks".to_owned()));
    }
    Ok(v.get("UserUnlocks").array().iter().filter_map(Value::u32).collect())
}

/// An unlock's answer: the player's score after it. An unlock the server already had counts as taken
/// (rcheevos's "User already has").
#[derive(Clone, Debug, PartialEq)]
pub struct Awarded {
    pub score: u32,
    pub softcore_score: u32,
    pub remaining: Option<u32>,
}

/// The answer to the unlock of `achievement`: a success only when it says so and names that achievement
/// (rc_client checks the id it gets back), so a reply that is some other server's, or another request's, is
/// not taken for the award.
pub fn awarded(text: &str, achievement: u32) -> Result<Awarded, Refused> {
    let (v, ok) = reply(text)?;
    let echoed = v.get("AchievementID").u32();
    if !ok {
        let r = refusal(&v);
        // The server's own words for an unlock it has already; if it names an achievement, that is this one.
        if r.error.starts_with("User already has") && echoed.map_or(true, |id| id == achievement) {
            return Ok(Awarded { score: 0, softcore_score: 0, remaining: None });
        }
        return Err(r);
    }
    if echoed != Some(achievement) {
        let named = echoed.map_or_else(|| "none".to_owned(), |id| id.to_string());
        return Err(Refused::not_an_answer(format!("not an answer of the API: it awards {named}, not {achievement}")));
    }
    Ok(Awarded {
        score: v.get("Score").u32().unwrap_or(0),
        softcore_score: v.get("SoftcoreScore").u32().unwrap_or(0),
        remaining: v.get("AchievementsRemaining").u32(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests() {
        let run = std::process::id();
        let fixture = format!("fixture-{run}&ss word!");
        assert_eq!(login_password("user", &fixture), format!("r=login2&u=user&p=fixture-{run}%26ss%20word%21"));
        assert_eq!(sets("user", "TOKEN", "abc"), "r=achievementsets&u=user&t=TOKEN&m=abc&v=2");
        assert_eq!(start_session("user", "T", 1995, "abc", false), "r=startsession&u=user&t=T&g=1995&h=0&m=abc");
        assert_eq!(unlocks("user", "T", 1995, false), "r=unlocks&u=user&t=T&g=1995&h=0");
        assert_eq!(user_unlocks(r#"{"Success":true,"UserUnlocks":[4292,4293],"GameID":1995}"#).unwrap(), [4292, 4293]);
    }

    /// rcheevos's test_rc_api_runtime.c, word for word.
    #[test]
    fn award_signatures() {
        let (u, t) = ("Username", "API_TOKEN");
        let cases = [
            (1234, true, "ABCDEF0123456789", 0, "a=1234&h=1&m=ABCDEF0123456789&v=b8aefaad6f9659e2164bc60da0c3b64d"),
            (1234, false, "ABABCBCBDEDEFFFF", 0, "a=1234&h=0&m=ABABCBCBDEDEFFFF&v=ed81d6ecf825f8cbe3ae1edace098892"),
            (5432, true, "", 0, "a=5432&h=1&v=31048257ab1788386e71ab0c222aa5c8"),
            (1234, true, "ABCDEF0123456789", 17, "a=1234&h=1&m=ABCDEF0123456789&o=17&v=b2326b09d61e9264eb5d3607d947317d"),
        ];
        for (id, hardcore, hash, ago, want) in cases {
            assert_eq!(award(u, t, id, hardcore, hash, ago), format!("r=awardachievement&u={u}&t={t}&{want}"));
        }
    }

    #[test]
    fn answers() {
        let l = login(r#"{"Success":true,"User":"Player","Token":"t0k","Score":12,"SoftcoreScore":3}"#).unwrap();
        assert_eq!((l.user.as_str(), l.token.as_str(), l.score, l.softcore_score), ("Player", "t0k", 12, 3));
        let refused = login(r#"{"Success":false,"Error":"Invalid User/Password combination.","Code":"invalid_credentials"}"#);
        assert_eq!(refused.unwrap_err().code, "invalid_credentials");
        assert!(login("<html>busy</html>").is_err());

        let g = game(concat!(
            r#"{"Success":true,"GameId":7,"Title":"A Game","ConsoleId":7,"Warning":"unknown client","Sets":[{"Type":"core","#,
            r#""Achievements":[{"ID":101000001,"Title":"Warning","MemAddr":"1=1.300.","Points":0,"Flags":3},"#,
            r#"{"ID":11,"Title":"First","Description":"Do it","MemAddr":"0xH0010=5","Points":10,"Flags":3,"BadgeName":"00001","Type":null},"#,
            r#"{"ID":12,"Title":"Test","MemAddr":"0=1","Points":1,"Flags":5}]}]}"#
        ))
        .unwrap();
        assert_eq!((g.id, g.console, g.achievements.len()), (7, 7, 3));
        assert!(g.achievements[0].warning() && !g.achievements[1].warning());
        assert!(g.achievements[1].promoted && !g.achievements[2].promoted);
        assert_eq!(g.achievements[1].memaddr, "0xH0010=5");

        let unknown = game(r#"{"Success":false,"Error":"Unknown game.","Code":"not_found","Status":404}"#).unwrap();
        assert_eq!((unknown.id, unknown.achievements.len()), (0, 0));
        assert!(game(r#"{"Success":false,"Error":"Access denied.","Code":"access_denied"}"#).is_err());

        let s = session(r#"{"Success":true,"Unlocks":[{"ID":11,"When":1700000000}],"HardcoreUnlocks":[],"ServerNow":1700000100}"#);
        assert_eq!(s.unwrap(), Session { softcore: vec![(11, 1700000000)], hardcore: vec![], server_now: 1700000100 });

        let a = awarded(r#"{"Success":true,"Score":0,"SoftcoreScore":10,"AchievementID":11,"AchievementsRemaining":93}"#, 11);
        assert_eq!(a.unwrap().remaining, Some(93));
        assert!(awarded(r#"{"Success":false,"Error":"User already has this achievement awarded."}"#, 11).is_ok());
        let had = r#"{"Success":false,"Error":"User already has hardcore and regular achievements awarded.","AchievementID":11}"#;
        assert!(awarded(had, 11).is_ok());
        assert!(awarded(had, 12).is_err());
        let gone = awarded(r#"{"Success":false,"Error":"Achievement not found"}"#, 11).unwrap_err();
        assert!(gone.answered && gone.code.is_empty());
    }

    /// A reply is the API's answer only when it says Success: true or false (with a reason). Anything else,
    /// whatever its status was, is not one and must neither pass for a yes nor for the server's final no.
    #[test]
    fn a_reply_that_is_not_the_apis_is_not_an_answer() {
        let fine = r#"{"Success":true,"Score":0,"SoftcoreScore":10,"AchievementID":11,"AchievementsRemaining":3}"#;
        let others = [
            "",
            "   ",
            "<html>502</html>",
            "{",
            "{}",
            r#"{"message":"Too Many Attempts."}"#,
            r#"{"Success":"true","AchievementID":11}"#,
            r#"{"Success":null,"AchievementID":11}"#,
            r#"{"Success":false}"#,
            r#"[{"Success":true,"AchievementID":11}]"#,
        ];
        assert!(awarded(fine, 11).is_ok());
        for text in others {
            let r = awarded(text, 11).unwrap_err();
            assert!(!r.answered && r.code.is_empty(), "{text}: {r:?}");
            assert_eq!(r.error, "not an answer of the API");
            assert!(!login(text).unwrap_err().answered, "{text}");
            assert!(!game(text).unwrap_err().answered, "{text}");
            assert!(!session(text).unwrap_err().answered, "{text}");
            assert!(!user_unlocks(text).unwrap_err().answered, "{text}");
        }
        // An award is the one asked for: another achievement's, or none named, is not.
        for text in [
            r#"{"Success":true,"Score":0,"SoftcoreScore":10,"AchievementID":12}"#,
            r#"{"Success":true,"Score":0,"SoftcoreScore":10}"#,
            r#"{"Success":true,"AchievementID":null}"#,
        ] {
            assert!(!awarded(text, 11).unwrap_err().answered, "{text}");
        }
        // The same rule for a set and a list of unlocks: a success that lacks the thing asked for.
        assert!(!game(r#"{"Success":true}"#).unwrap_err().answered);
        assert!(!game(r#"{"Success":true,"Title":"A Game","Sets":[]}"#).unwrap_err().answered);
        assert!(!user_unlocks(r#"{"Success":true}"#).unwrap_err().answered);
        assert!(!user_unlocks(r#"{"Success":true,"UserUnlocks":null}"#).unwrap_err().answered);
        assert_eq!(user_unlocks(r#"{"Success":true,"UserUnlocks":[]}"#).unwrap(), Vec::<u32>::new());
        assert_eq!(game(r#"{"Success":true,"GameId":3,"Sets":[]}"#).unwrap().id, 3);
        // Its not_found is the API's own: a hash without a game. A "no" is an answer.
        let unknown = game(r#"{"Success":false,"Error":"Unknown game.","Code":"not_found"}"#).unwrap();
        assert_eq!(unknown.id, 0);
        assert!(game(r#"{"Success":false,"Error":"Access denied.","Code":"access_denied"}"#).unwrap_err().answered);
    }
}
