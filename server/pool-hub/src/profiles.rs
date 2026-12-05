//! Contributor profiles (POOL77): a nickname and an optional picture for a
//! wallet, and the public list of the people who lend to the pool.
//!
//! - `GET    /pool/v1/contributors`: the pool in one line, the people
//!   (machines grouped by the wallet they earn into), and the open seats.
//! - `GET    /pool/v1/profile/{id}`: one contributor, listed or not.
//! - `PUT    /pool/v1/profile`: set your nickname and picture, signed by the
//!   wallet's key (`MeshKore-Sig`). `DELETE` removes it.
//! - `GET    /pool/v1/avatar/{id}`: an uploaded picture, once listed.
//! - `PUT    /pool/v1/admin/profiles`: profiles the operator sets (bearer).
//!
//! Rules this module holds:
//! - Only the wallet's key writes its profile; a nonce is good once; writes
//!   are counted per network before any signature work.
//! - A profile is listed only when a machine earns into it (connected now or
//!   known to the ledger), or when the operator set it. Unlisted profiles are
//!   forgotten after [`UNLISTED_TTL_SECS`], and their names freed.
//! - Nicknames are short ASCII, unique by a look-alike skeleton, and never a
//!   look-alike of a reserved name.
//! - A picture is a PNG, JPEG or WebP checked by its bytes, and is served only
//!   once the profile is listed. The public list never carries image bytes.
//! - Nothing here holds an address, a host name or an email.

use crate::agent::{verify_sig, NONCES, SIG_HEADER};
use crate::api::ClientIp;
use crate::credits::{parse_wallet, Ledger, LedgerData, WALLET_PREFIX};
use crate::hub::{public_alias, short, unix_now};
use crate::AppState;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use tracing::{info, warn};

pub const CONTRIBUTORS_PATH: &str = "/pool/v1/contributors";
pub const PROFILE_PATH: &str = "/pool/v1/profile";
pub const PROFILE_ID_PATH: &str = "/pool/v1/profile/{id}";
pub const AVATAR_PATH: &str = "/pool/v1/avatar/{id}";
pub const ADMIN_PATH: &str = "/pool/v1/admin/profiles";

/// A data URL picture, at most this many characters (about 44 KB of image).
pub const MAX_AVATAR_CHARS: usize = 60_000;
/// A profile write is refused above this many bytes, before it is hashed.
pub const MAX_BODY: usize = 80 * 1024;
/// A profile that no machine earned into is forgotten after a week.
pub const UNLISTED_TTL_SECS: u64 = 7 * 24 * 3600;
/// Profile writes per network per hour.
pub const WRITES_PER_HOUR: u32 = 30;
/// Profiles kept at most; past it, new unlisted ones are refused.
pub const MAX_PROFILES: usize = 5_000;
/// Empty seats shown after the people, unless `HYVERK_OPEN_SEATS` says.
pub const OPEN_SEATS: usize = 7;

const RESERVED: &[&str] = &["admin", "administrator", "meshkore", "anonymous", "operator", "hub", "root", "system", "support", "moderator", "official", "staff", "asimovia"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub nickname: String,
    /// `face:<seed>`, or `None` for the face made from the id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub face: Option<String>,
    /// An uploaded picture: its type and its bytes (base64).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<Picture>,
    pub created: u64,
    pub updated: u64,
    /// Set by the operator, not signed by the wallet.
    #[serde(default)]
    pub curated: bool,
    /// Curated only: machines that belong to it besides those earning into
    /// its id (full hex ids).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Picture {
    pub mime: String,
    pub b64: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ProfilesFile {
    #[serde(default)]
    profiles: BTreeMap<String, Profile>,
}

/// The profiles, kept in a JSON file beside the credits ledger.
pub struct Profiles {
    path: Option<PathBuf>,
    state: Mutex<(BTreeMap<String, Profile>, bool)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileError {
    Nickname(&'static str),
    Avatar(&'static str),
    Taken,
    Full,
}

impl ProfileError {
    fn reply(&self) -> Response {
        match self {
            Self::Nickname(m) | Self::Avatar(m) => err(StatusCode::BAD_REQUEST, m),
            Self::Taken => err(StatusCode::CONFLICT, "nickname taken"),
            Self::Full => err(StatusCode::SERVICE_UNAVAILABLE, "no room for new profiles now; try later"),
        }
    }
}

impl Profiles {
    pub fn open(path: Option<PathBuf>) -> Self {
        let map = path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok().map(|t| (p, t)))
            .and_then(|(p, t)| match serde_json::from_str::<ProfilesFile>(&t) {
                Ok(f) => {
                    info!(profiles = f.profiles.len(), "Profiles loaded");
                    Some(f.profiles)
                }
                Err(e) => {
                    warn!(path = %p.display(), error = %e, "Profiles file unreadable; starting empty beside it");
                    let _ = std::fs::rename(p, p.with_extension("corrupt"));
                    None
                }
            })
            .unwrap_or_default();
        Self { path, state: Mutex::new((map, false)) }
    }

    /// `HYVERK_PROFILES_FILE`, else `profiles.json` beside
    /// `HYVERK_CREDITS_FILE`, else memory only.
    pub fn from_env() -> Self {
        let explicit = std::env::var_os("HYVERK_PROFILES_FILE").filter(|p| !p.is_empty()).map(PathBuf::from);
        let beside = || {
            std::env::var_os("HYVERK_CREDITS_FILE")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
                .and_then(|p| p.parent().map(|d| d.join("profiles.json")))
        };
        Self::open(explicit.or_else(beside))
    }

    pub fn snapshot(&self) -> BTreeMap<String, Profile> {
        self.state.lock().unwrap().0.clone()
    }

    pub fn get(&self, id: &str) -> Option<Profile> {
        self.state.lock().unwrap().0.get(id).cloned()
    }

    /// The wallet `id` sets its own profile. `avatar` is `None`, `face:<seed>`
    /// or a picture data URL. A picture kept from before stays when the
    /// write says `"keep"`.
    pub fn set(&self, id: &str, nickname: &str, avatar: Option<&str>, now: u64) -> Result<Profile, ProfileError> {
        let nickname = check_nickname(nickname)?;
        let avatar = check_avatar(avatar)?;
        let mut st = self.state.lock().unwrap();
        if taken(&st.0, &nickname, id) {
            return Err(ProfileError::Taken);
        }
        if !st.0.contains_key(id) && st.0.len() >= MAX_PROFILES {
            return Err(ProfileError::Full);
        }
        let old = st.0.get(id).cloned();
        let (face, picture) = match avatar {
            Avatar::Keep => (old.as_ref().and_then(|p| p.face.clone()), old.as_ref().and_then(|p| p.picture.clone())),
            Avatar::Face(seed) => (Some(seed), None),
            Avatar::Picture(p) => (None, Some(p)),
            Avatar::None => (None, None),
        };
        let p = Profile { nickname, face, picture, created: old.as_ref().map_or(now, |o| o.created), updated: now, curated: false, nodes: Vec::new() };
        st.0.insert(id.to_string(), p.clone());
        st.1 = true;
        Ok(p)
    }

    pub fn remove(&self, id: &str) -> bool {
        let mut st = self.state.lock().unwrap();
        let gone = st.0.remove(id).is_some();
        st.1 |= gone;
        gone
    }

    /// The operator's profiles replace the curated ones there were; entries
    /// with `remove` delete any profile (moderation). Checked as a whole:
    /// nothing changes when one entry is wrong.
    pub fn set_curated(&self, entries: &[AdminEntry], now: u64) -> Result<usize, String> {
        let mut st = self.state.lock().unwrap();
        let mut next = st.0.clone();
        next.retain(|_, p| !p.curated);
        let mut count = 0;
        for e in entries {
            let id = parse_wallet(&e.id).ok_or_else(|| format!("{}: id must be 64 hex or mkw_ and 64 hex", e.id))?;
            if e.remove {
                next.remove(&id);
                continue;
            }
            let nickname = check_nickname(e.nickname.as_deref().unwrap_or("")).map_err(|er| format!("{}: {er:?}", e.id))?;
            if taken(&next, &nickname, &id) {
                return Err(format!("{nickname}: nickname taken"));
            }
            let (face, picture) = match check_avatar(e.avatar.as_deref()).map_err(|er| format!("{}: {er:?}", e.id))? {
                Avatar::Face(s) => (Some(s), None),
                Avatar::Picture(p) => (None, Some(p)),
                Avatar::Keep | Avatar::None => (None, None),
            };
            let nodes = e.nodes.iter().map(|n| parse_wallet(n).ok_or_else(|| format!("{n}: node ids are 64 hex"))).collect::<Result<Vec<_>, _>>()?;
            let created = st.0.get(&id).map_or(now, |p| p.created);
            next.insert(id, Profile { nickname, face, picture, created, updated: now, curated: true, nodes });
            count += 1;
        }
        st.0 = next;
        st.1 = true;
        Ok(count)
    }

    /// Forget unlisted profiles older than [`UNLISTED_TTL_SECS`].
    pub fn expire(&self, listed: &BTreeSet<String>, now: u64) {
        let mut st = self.state.lock().unwrap();
        let before = st.0.len();
        st.0.retain(|id, p| p.curated || listed.contains(id) || now < p.updated.saturating_add(UNLISTED_TTL_SECS));
        if st.0.len() != before {
            st.1 = true;
        }
    }

    pub fn flush(&self) {
        let Some(path) = &self.path else { return };
        let json = {
            let mut st = self.state.lock().unwrap();
            if !st.1 {
                return;
            }
            st.1 = false;
            serde_json::to_vec(&ProfilesFile { profiles: st.0.clone() })
        };
        let Ok(json) = json else { return };
        let tmp = path.with_extension("tmp");
        if let Err(e) = std::fs::write(&tmp, &json).and_then(|_| std::fs::rename(&tmp, path)) {
            warn!(path = %path.display(), error = %e, "Profiles not saved; will retry");
            self.state.lock().unwrap().1 = true;
        }
    }
}

pub static PROFILES: LazyLock<Profiles> = LazyLock::new(Profiles::from_env);

/// The operator's entry in `PUT /pool/v1/admin/profiles`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AdminEntry {
    pub id: String,
    #[serde(default)]
    pub nickname: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub nodes: Vec<String>,
    #[serde(default)]
    pub remove: bool,
}

// ── Nicknames ──────────────────────────────────────────────────────────────

/// What a name looks like, so look-alikes compare equal: lower case,
/// digits read as the letters they resemble, separators dropped, `rn` as
/// `m`, `vv` as `w`, and repeats folded.
pub fn skeleton(name: &str) -> String {
    let mapped: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| match c.to_ascii_lowercase() {
            '0' => 'o',
            '1' | 'i' | '!' => 'l',
            '3' => 'e',
            '4' => 'a',
            '5' => 's',
            '6' => 'g',
            '7' => 't',
            '8' => 'b',
            '9' => 'g',
            c => c,
        })
        .collect();
    let mapped = mapped.replace("rn", "m").replace("vv", "w");
    let mut out = String::with_capacity(mapped.len());
    for c in mapped.chars() {
        if !out.ends_with(c) {
            out.push(c);
        }
    }
    out
}

/// 2–20 characters of ASCII letters, digits, space, `.`, `_`, `-`; starts
/// with a letter or a digit; not a look-alike of a reserved name.
pub fn check_nickname(raw: &str) -> Result<String, ProfileError> {
    let n = raw.trim();
    if n.len() < 2 || n.len() > 20 {
        return Err(ProfileError::Nickname("nickname: 2 to 20 characters"));
    }
    if !n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-')) {
        return Err(ProfileError::Nickname("nickname: letters a-z, digits, space, dot, dash or underscore"));
    }
    if !n.starts_with(|c: char| c.is_ascii_alphanumeric()) || n.contains("  ") {
        return Err(ProfileError::Nickname("nickname: start with a letter or a digit, single spaces"));
    }
    let sk = skeleton(n);
    if sk.len() < 2 {
        return Err(ProfileError::Nickname("nickname: needs at least two letters or digits"));
    }
    if RESERVED.iter().any(|r| sk.contains(&skeleton(r))) {
        return Err(ProfileError::Nickname("nickname: that name is reserved"));
    }
    Ok(n.to_string())
}

fn taken(map: &BTreeMap<String, Profile>, nickname: &str, except: &str) -> bool {
    let sk = skeleton(nickname);
    map.iter().any(|(id, p)| id != except && skeleton(&p.nickname) == sk)
}

// ── Avatars ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum Avatar {
    None,
    Keep,
    Face(String),
    Picture(Picture),
}

/// `None`; `keep`; `face:<seed>` (1–40 of `A-Za-z0-9_-`); or a PNG, JPEG or
/// WebP data URL of at most [`MAX_AVATAR_CHARS`], whose bytes are what it says.
pub fn check_avatar(raw: Option<&str>) -> Result<Avatar, ProfileError> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else { return Ok(Avatar::None) };
    if raw == "keep" {
        return Ok(Avatar::Keep);
    }
    if let Some(seed) = raw.strip_prefix("face:") {
        if seed.is_empty() || seed.len() > 40 || !seed.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return Err(ProfileError::Avatar("avatar: face seed is 1 to 40 of a-z, 0-9, _ or -"));
        }
        return Ok(Avatar::Face(seed.to_string()));
    }
    if raw.len() > MAX_AVATAR_CHARS {
        return Err(ProfileError::Avatar("avatar: picture too large (resize it to 160x160)"));
    }
    let (mime, b64) = ["image/png", "image/jpeg", "image/webp"]
        .iter()
        .find_map(|m| raw.strip_prefix(&format!("data:{m};base64,")).map(|b| (*m, b)))
        .ok_or(ProfileError::Avatar("avatar: a PNG, JPEG or WebP data URL, or face:<seed>"))?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).map_err(|_| ProfileError::Avatar("avatar: bad base64"))?;
    if sniff(&bytes) != Some(mime) {
        return Err(ProfileError::Avatar("avatar: the picture's bytes are not the type it names"));
    }
    Ok(Avatar::Picture(Picture { mime: mime.to_string(), b64: b64.to_string() }))
}

/// The image type its first bytes say, among the three accepted.
pub fn sniff(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        Some("image/png")
    } else if b.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

// ── The contributors view ──────────────────────────────────────────────────

/// A machine connected now, as the hub sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Machine {
    pub id: String,
    pub os: String,
    pub hardware: String,
    pub lending: bool,
    pub role: Option<&'static str>,
    pub serving: bool,
    pub lent_bytes: u64,
}

/// One person (or one anonymous wallet) and their machines.
#[derive(Debug, Clone)]
pub struct Entry {
    pub id: String,
    pub profile: Option<Profile>,
    pub listed: bool,
    pub machines: Vec<String>,
    pub json: Value,
}

/// Every owner of a machine the ledger knows or that is connected, plus
/// every profile; owners are the wallet each machine earns into, or the
/// curated profile that names it.
pub fn entries(profiles: &BTreeMap<String, Profile>, data: &LedgerData, online: &[Machine], now: u64) -> Vec<Entry> {
    let online_by: HashMap<&str, &Machine> = online.iter().map(|m| (m.id.as_str(), m)).collect();
    let claimed: HashMap<&str, &str> =
        profiles.iter().filter(|(_, p)| p.curated).flat_map(|(id, p)| p.nodes.iter().map(move |n| (n.as_str(), id.as_str()))).collect();
    let known: BTreeSet<&str> = data.nodes.keys().map(String::as_str).chain(online.iter().map(|m| m.id.as_str())).collect();
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for node in known {
        let owner = claimed.get(node).map(|s| s.to_string()).unwrap_or_else(|| Ledger::wallet_in(data, node));
        groups.entry(owner).or_default().push(node.to_string());
    }
    for id in profiles.keys() {
        groups.entry(id.clone()).or_default();
    }
    let today = crate::credits::utc_day(now);
    groups
        .into_iter()
        .filter_map(|(owner, nodes)| {
            let profile = profiles.get(&owner).cloned();
            let mut accounts: BTreeSet<&str> = nodes.iter().map(String::as_str).collect();
            accounts.insert(owner.as_str());
            let (mut earned, mut spent) = (0u64, 0u64);
            for a in &accounts {
                let b = Ledger::balance_in(data, a);
                earned += b.earned;
                spent += b.spent;
            }
            let (mut online_30d, mut requests_30d, mut tokens_served, mut last_day, mut first_day) = (0u64, 0u64, 0u64, None::<u64>, None::<u64>);
            for n in &nodes {
                tokens_served += data.nodes.get(n).map_or(0, |c| c.tokens_served);
                for (day, row) in data.days.get(n).into_iter().flatten() {
                    if day + crate::credits::DAYS_KEPT > today {
                        online_30d += row.online_secs;
                        requests_30d += row.served_requests;
                    }
                    if row.online_secs > 0 {
                        last_day = Some(last_day.map_or(*day, |d: u64| d.max(*day)));
                    }
                    first_day = Some(first_day.map_or(*day, |d: u64| d.min(*day)));
                }
            }
            let joined = accounts
                .iter()
                .filter_map(|a| data.accounts.get(*a).map(|x| x.first_seen))
                .filter(|t| *t > 0)
                .chain(first_day.map(|d| d * 86_400))
                .chain(profile.as_ref().map(|p| p.created))
                .min();
            let mut machines: Vec<Value> = nodes
                .iter()
                .map(|n| match online_by.get(n.as_str()) {
                    Some(m) => json!({
                        "id": short(n), "name": public_alias(n), "os": m.os, "hardware": m.hardware,
                        "online": true, "lending": m.lending, "role": m.role, "serving": m.serving, "lent_bytes": m.lent_bytes,
                    }),
                    None => json!({ "id": short(n), "name": public_alias(n), "os": null, "hardware": null, "online": false, "lending": false, "role": null, "serving": false, "lent_bytes": 0 }),
                })
                .collect();
            machines.sort_by_key(|m| !m["online"].as_bool().unwrap_or(false));
            let any_online = nodes.iter().any(|n| online_by.contains_key(n.as_str()));
            let serving = nodes.iter().any(|n| online_by.get(n.as_str()).is_some_and(|m| m.serving));
            let curated = profile.as_ref().is_some_and(|p| p.curated);
            let listed = curated || !nodes.is_empty();
            let active = any_online || earned > 0 || tokens_served > 0 || online_30d > 0;
            if profile.is_none() && !active {
                return None;
            }
            let (nickname, avatar) = match &profile {
                Some(p) => {
                    let avatar = match (&p.picture, &p.face) {
                        (Some(_), _) if listed => format!("/pool/v1/avatar/{owner}?v={}", p.updated),
                        (_, Some(seed)) => format!("face:{seed}"),
                        _ => format!("face:{}", &owner[..owner.len().min(16)]),
                    };
                    (p.nickname.clone(), avatar)
                }
                None => (format!("Anonymous {}", &owner[..owner.len().min(4)]), format!("face:{}", &owner[..owner.len().min(16)])),
            };
            let json = json!({
                "id": owner,
                "wallet": format!("{WALLET_PREFIX}{owner}"),
                "nickname": nickname,
                "avatar": avatar,
                "picture_pending": profile.as_ref().is_some_and(|p| p.picture.is_some()) && !listed,
                "anonymous": profile.is_none(),
                "curated": curated,
                "listed": listed,
                "online": any_online,
                "serving": serving,
                "machines": machines,
                "joined": joined,
                "last_seen_day": if any_online { Some(crate::balance::day_iso(today)) } else { last_day.map(crate::balance::day_iso) },
                "stats": {
                    "earned": earned,
                    "spent": spent,
                    "tokens_served": tokens_served,
                    "online_secs_30d": online_30d,
                    "requests_served_30d": requests_30d,
                },
            });
            Some(Entry { id: owner, profile, listed, machines: nodes, json })
        })
        .collect()
}

/// The public list: listed entries, people online first, then by credits
/// earned.
pub fn public_list(entries: &[Entry]) -> Vec<Value> {
    let mut list: Vec<&Entry> = entries.iter().filter(|e| e.listed).collect();
    list.sort_by(|a, b| {
        let on = |e: &Entry| e.json["online"].as_bool().unwrap_or(false);
        let earned = |e: &Entry| e.json["stats"]["earned"].as_u64().unwrap_or(0);
        on(b).cmp(&on(a)).then(earned(b).cmp(&earned(a))).then(a.id.cmp(&b.id))
    });
    list.into_iter().map(|e| e.json.clone()).collect()
}

fn open_seats() -> usize {
    std::env::var("HYVERK_OPEN_SEATS").ok().and_then(|v| v.parse().ok()).unwrap_or(OPEN_SEATS)
}

fn current(s: &AppState) -> Vec<Entry> {
    let now = unix_now();
    let data = s.hub.ledger.snapshot();
    let list = entries(&PROFILES.snapshot(), &data, &s.hub.machines(), now);
    let listed: BTreeSet<String> = list.iter().filter(|e| e.listed).map(|e| e.id.clone()).collect();
    PROFILES.expire(&listed, now);
    list
}

// ── HTTP ───────────────────────────────────────────────────────────────────

fn reply(status: StatusCode, body: Value) -> Response {
    let mut r = (status, Json(body)).into_response();
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    r
}

fn err(status: StatusCode, msg: &str) -> Response {
    reply(status, json!({ "error": msg }))
}

pub async fn contributors(State(s): State<AppState>) -> Response {
    let list = current(&s);
    let stats = s.hub.stats();
    let state = serde_json::to_value(stats.state).unwrap_or(Value::Null);
    let pool = json!({
        "state": state,
        "model_name": stats.model.as_ref().map(|m| m.name.clone()),
        "waiting_model_name": stats.waiting.as_ref().map(|w| w.model_name.clone()),
        "nodes_online": stats.nodes_online,
        "nodes_lending": stats.nodes_lending,
        "lent_bytes": stats.lent_bytes,
        "out_tps": (stats.traffic.tokens_per_sec > 0.0).then_some((stats.traffic.tokens_per_sec * 10.0).round() / 10.0),
        "tokens_served_total": stats.traffic.tokens_total + stats.traffic.prompt_tokens_total,
    });
    reply(StatusCode::OK, json!({ "updated": unix_now(), "pool": pool, "contributors": public_list(&list), "open_seats": open_seats() }))
}

/// `id`: 64 hex, `mkw_` and 64 hex, or a node id prefix of 8 or more.
fn resolve(s: &AppState, raw: &str) -> Option<String> {
    parse_wallet(raw).or_else(|| s.hub.ledger.resolve(raw))
}

pub async fn profile_get(State(s): State<AppState>, Path(raw): Path<String>) -> Response {
    let Some(id) = resolve(&s, &raw) else { return err(StatusCode::NOT_FOUND, "no such profile or machine") };
    let list = current(&s);
    // A machine id names the person its machine earns for.
    let hit = list.iter().find(|e| e.id == id).or_else(|| list.iter().find(|e| e.machines.contains(&id)));
    match hit {
        Some(e) => reply(StatusCode::OK, e.json.clone()),
        None => err(StatusCode::NOT_FOUND, "no such profile or machine"),
    }
}

pub async fn avatar(State(s): State<AppState>, Path(raw): Path<String>) -> Response {
    let Some(id) = parse_wallet(&raw) else { return err(StatusCode::NOT_FOUND, "no picture") };
    let Some(Picture { mime, b64 }) = PROFILES.get(&id).and_then(|p| p.picture) else { return err(StatusCode::NOT_FOUND, "no picture") };
    if !current(&s).iter().any(|e| e.id == id && e.listed) {
        return err(StatusCode::NOT_FOUND, "no picture");
    }
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) else { return err(StatusCode::NOT_FOUND, "no picture") };
    let mut r = bytes.into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_str(&mime).unwrap_or(HeaderValue::from_static("application/octet-stream")));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=86400"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; sandbox"));
    r
}

static WRITES: LazyLock<crate::agent::CallGate> = LazyLock::new(Default::default);

/// The wallet that signed this write, or the refusal. Writes are counted
/// per network first, so a flood of fresh keys costs no signature checks.
fn signer(headers: &HeaderMap, ip: Option<std::net::IpAddr>, method: &str, body: &[u8]) -> Result<String, Response> {
    let now = unix_now();
    if !WRITES.admit(&crate::credits::network_of(ip), WRITES_PER_HOUR, now) {
        return Err(err(StatusCode::TOO_MANY_REQUESTS, "too many profile changes from this network; try in an hour"));
    }
    if body.len() > MAX_BODY {
        return Err(err(StatusCode::PAYLOAD_TOO_LARGE, "profile too large"));
    }
    headers
        .get(SIG_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|sig| verify_sig(sig, method, PROFILE_PATH, body, now).ok())
        .filter(|(pubkey, nonce)| NONCES.remember(pubkey, nonce, now))
        .map(|(pubkey, _)| pubkey)
        .ok_or_else(|| err(StatusCode::UNAUTHORIZED, "sign with your wallet key (MeshKore-Sig v1); each signature is good once"))
}

#[derive(Deserialize)]
struct ProfileBody {
    nickname: String,
    /// Missing keeps the current avatar; `null` goes back to the face.
    #[serde(default = "keep")]
    avatar: Option<String>,
}

fn keep() -> Option<String> {
    Some("keep".into())
}

pub async fn profile_put(State(s): State<AppState>, ClientIp(ip): ClientIp, headers: HeaderMap, body: Bytes) -> Response {
    let id = match signer(&headers, ip, "PUT", &body) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let Ok(req) = serde_json::from_slice::<ProfileBody>(&body) else {
        return err(StatusCode::BAD_REQUEST, "body: {\"nickname\": \"...\", \"avatar\": \"face:...\" | data URL | null}");
    };
    if let Err(e) = PROFILES.set(&id, &req.nickname, req.avatar.as_deref(), unix_now()) {
        return e.reply();
    }
    info!(wallet = short(&id), "Profile set");
    PROFILES.flush();
    let list = current(&s);
    match list.into_iter().find(|e| e.id == id) {
        Some(e) => reply(StatusCode::OK, e.json),
        None => err(StatusCode::INTERNAL_SERVER_ERROR, "profile saved but not found"),
    }
}

pub async fn profile_delete(ClientIp(ip): ClientIp, headers: HeaderMap, body: Bytes) -> Response {
    let id = match signer(&headers, ip, "DELETE", &body) {
        Ok(id) => id,
        Err(r) => return r,
    };
    PROFILES.remove(&id);
    PROFILES.flush();
    info!(wallet = short(&id), "Profile removed");
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Deserialize)]
struct AdminBody {
    profiles: Vec<AdminEntry>,
}

pub async fn admin_put(headers: HeaderMap, body: Bytes) -> Response {
    if !crate::balance::admin_ok(&headers) {
        return err(StatusCode::UNAUTHORIZED, "admin: bearer token required");
    }
    let Ok(req) = serde_json::from_slice::<AdminBody>(&body) else {
        return err(StatusCode::BAD_REQUEST, "body: {\"profiles\": [{\"id\", \"nickname\", \"avatar\", \"nodes\", \"remove\"}]}");
    };
    match PROFILES.set_curated(&req.profiles, unix_now()) {
        Ok(n) => {
            info!(curated = n, "Operator profiles set");
            PROFILES.flush();
            let mut r = reply(StatusCode::OK, json!({ "curated": n }));
            r.headers_mut().remove(header::ACCESS_CONTROL_ALLOW_ORIGIN);
            r
        }
        Err(e) => err(StatusCode::BAD_REQUEST, &e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credits::{Binding, DayRow, NodeCredit};

    const W: &str = "aa00000000000000000000000000000000000000000000000000000000000001";
    const N1: &str = "bb00000000000000000000000000000000000000000000000000000000000002";
    const N2: &str = "cc00000000000000000000000000000000000000000000000000000000000003";

    fn png() -> String {
        let mut b = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        b.extend_from_slice(&[0; 16]);
        format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(b))
    }

    fn machine(id: &str) -> Machine {
        Machine { id: id.into(), os: "macos".into(), hardware: "Apple M5".into(), lending: true, role: Some("worker"), serving: true, lent_bytes: 10 }
    }

    #[test]
    fn nicknames_are_short_ascii_and_never_a_reserved_look_alike() {
        assert_eq!(check_nickname("  ana_b  "), Ok("ana_b".into()));
        assert!(check_nickname("ana").is_ok());
        for bad in ["a", "", "x".repeat(21).as_str(), "ana<b>", "аna" /* Cyrillic а */, " -ana", "an  a", "MeshK0re", "adm1n", "the ADMIN", "an0nym0us"] {
            assert!(check_nickname(bad).is_err(), "{bad:?} must be refused");
        }
    }

    #[test]
    fn look_alike_nicknames_are_taken() {
        let p = Profiles::open(None);
        p.set(W, "Paula", None, 1).unwrap();
        assert_eq!(p.set(N1, "pau1a", None, 1), Err(ProfileError::Taken));
        assert_eq!(p.set(N1, "P.A.U.L.A", None, 1), Err(ProfileError::Taken));
        // Negative control: a different name passes, and the owner may rename.
        assert!(p.set(N1, "Paulo", None, 1).is_ok());
        assert!(p.set(W, "paula", None, 2).is_ok());
    }

    #[test]
    fn avatars_are_faces_or_checked_pictures() {
        assert_eq!(check_avatar(None), Ok(Avatar::None));
        assert_eq!(check_avatar(Some("face:ana-1")), Ok(Avatar::Face("ana-1".into())));
        assert!(matches!(check_avatar(Some(&png())), Ok(Avatar::Picture(_))));
        // A JPEG labelled PNG, SVG, scripts and oversize are refused.
        let jpeg_as_png = format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode([0xff, 0xd8, 0xff, 0, 0, 0]));
        let huge = format!("data:image/png;base64,{}", "A".repeat(MAX_AVATAR_CHARS));
        for bad in [jpeg_as_png.as_str(), "data:image/svg+xml;base64,PHN2Zz4=", "javascript:alert(1)", "face:<b>", "https://x/y.png", huge.as_str()] {
            assert!(check_avatar(Some(bad)).is_err(), "{bad:.40} must be refused");
        }
    }

    #[test]
    fn machines_group_by_the_wallet_they_earn_into() {
        let mut d = LedgerData::default();
        d.nodes.insert(N1.into(), NodeCredit { credits: 100.0, to_wallet: 100.0, tokens_served: 500, ..Default::default() });
        d.nodes.insert(N2.into(), NodeCredit { credits: 40.0, tokens_served: 200, ..Default::default() });
        d.bindings.insert(N1.into(), Binding { wallet: W.into(), since: 0 });
        d.wallets.insert(W.into(), crate::credits::WalletBook { earned: 100.0, ..Default::default() });
        d.days.entry(N1.into()).or_default().insert(crate::credits::utc_day(1_000_000), DayRow { online_secs: 600, served_requests: 3, ..Default::default() });
        let mut profiles = BTreeMap::new();
        profiles.insert(W.to_string(), Profile { nickname: "ana".into(), face: None, picture: None, created: 5, updated: 5, curated: false, nodes: vec![] });
        let list = entries(&profiles, &d, &[machine(N1)], 1_000_000);
        let ana = list.iter().find(|e| e.id == W).expect("the wallet's person");
        assert!(ana.listed);
        assert_eq!(ana.machines, vec![N1.to_string()]);
        assert_eq!(ana.json["stats"]["earned"], 100, "earned once, not twice (node and wallet)");
        assert_eq!(ana.json["stats"]["tokens_served"], 500);
        assert_eq!(ana.json["stats"]["online_secs_30d"], 600);
        assert_eq!(ana.json["online"], true);
        // The machine with no profile is an anonymous contributor of its own.
        let anon = list.iter().find(|e| e.id == N2).expect("anonymous machine");
        assert_eq!(anon.json["anonymous"], true);
        assert_eq!(anon.json["stats"]["earned"], 40);
    }

    #[test]
    fn a_profile_with_no_machine_is_not_listed_and_hides_its_picture() {
        let p = Profiles::open(None);
        p.set(W, "ana", Some(&png()), 1).unwrap();
        let list = entries(&p.snapshot(), &LedgerData::default(), &[], 10);
        let e = list.iter().find(|e| e.id == W).unwrap();
        assert!(!e.listed);
        assert!(public_list(&list).is_empty());
        assert!(e.json["avatar"].as_str().unwrap().starts_with("face:"), "no picture before it is listed");
        assert_eq!(e.json["picture_pending"], true);
        // Negative control: once a machine earns into it, it is listed with its picture.
        let mut d = LedgerData::default();
        d.bindings.insert(N1.into(), Binding { wallet: W.into(), since: 0 });
        let list = entries(&p.snapshot(), &d, &[machine(N1)], 10);
        let e = list.iter().find(|e| e.id == W).unwrap();
        assert!(e.listed);
        assert!(e.json["avatar"].as_str().unwrap().starts_with("/pool/v1/avatar/"));
        assert_eq!(public_list(&list).len(), 1);
    }

    #[test]
    fn unlisted_profiles_expire_and_free_their_name() {
        let p = Profiles::open(None);
        p.set(W, "ana", None, 0).unwrap();
        p.expire(&BTreeSet::new(), UNLISTED_TTL_SECS - 1);
        assert!(p.get(W).is_some(), "kept inside the week");
        p.expire(&BTreeSet::from([W.to_string()]), UNLISTED_TTL_SECS * 2);
        assert!(p.get(W).is_some(), "a listed profile never expires");
        p.expire(&BTreeSet::new(), UNLISTED_TTL_SECS * 2);
        assert!(p.get(W).is_none());
        assert!(p.set(N1, "ana", None, 0).is_ok(), "the name is free again");
    }

    #[test]
    fn curated_profiles_claim_machines_and_replace_as_a_whole() {
        let p = Profiles::open(None);
        p.set(W, "ana", None, 0).unwrap();
        let e = |id: &str, nick: &str, nodes: &[&str]| AdminEntry { id: id.into(), nickname: Some(nick.into()), avatar: Some("face:x".into()), nodes: nodes.iter().map(|s| s.to_string()).collect(), remove: false };
        assert_eq!(p.set_curated(&[e(N1, "bo", &[N1, N2])], 1), Ok(1));
        let list = entries(&p.snapshot(), &LedgerData::default(), &[machine(N2)], 10);
        let bo = list.iter().find(|x| x.id == N1).unwrap();
        assert!(bo.listed && bo.json["curated"] == true);
        assert!(bo.machines.contains(&N2.to_string()), "the operator's claim groups the machine");
        // A wrong entry changes nothing; the wallet's own profile is kept.
        assert!(p.set_curated(&[e(N2, "ana", &[])], 2).is_err(), "nickname of a signed profile");
        assert!(p.get(N1).is_some());
        // A new list replaces the old curated profiles; remove deletes any.
        let rm = AdminEntry { id: W.into(), remove: true, ..Default::default() };
        assert_eq!(p.set_curated(&[e(N2, "cy", &[]), rm], 3), Ok(1));
        assert!(p.get(N1).is_none() && p.get(W).is_none() && p.get(N2).is_some());
    }

    #[test]
    fn a_write_without_avatar_keeps_the_picture_and_null_resets_it() {
        let parse = |b: &str| serde_json::from_str::<ProfileBody>(b).unwrap().avatar;
        assert_eq!(parse(r#"{"nickname":"a"}"#).as_deref(), Some("keep"));
        assert_eq!(parse(r#"{"nickname":"a","avatar":null}"#), None);
        let p = Profiles::open(None);
        p.set(W, "keeper", Some(&png()), 1).unwrap();
        p.set(W, "keeper2", parse(r#"{"nickname":"a"}"#).as_deref(), 2).unwrap();
        assert!(p.get(W).unwrap().picture.is_some(), "kept");
        p.set(W, "keeper2", parse(r#"{"nickname":"a","avatar":null}"#).as_deref(), 3).unwrap();
        assert!(p.get(W).unwrap().picture.is_none(), "reset");
    }

    #[test]
    fn the_file_keeps_profiles_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.json");
        let p = Profiles::open(Some(path.clone()));
        p.set(W, "ana", Some(&png()), 1).unwrap();
        p.flush();
        let again = Profiles::open(Some(path));
        assert_eq!(again.get(W).unwrap().nickname, "ana");
        assert!(again.get(W).unwrap().picture.is_some());
    }

    fn app() -> AppState {
        let hub = std::sync::Arc::new(crate::hub::PoolHub::new(hyverk_pool::catalog::Catalog::builtin(), crate::hub::PoolConfig::default()));
        let relay = hub.relay.clone();
        let (_tx, feed) = tokio::sync::watch::channel::<std::sync::Arc<str>>("{}".into());
        AppState { hub, relay, feed }
    }

    /// Only the wallet's key writes its profile, and a signed write is good
    /// once. Negative controls: unsigned, signed by another key for another
    /// body, and replayed writes are refused; a fresh signature passes.
    #[tokio::test]
    async fn only_the_wallet_key_writes_its_profile_once_per_signature() {
        use hyverk_pool::identity::NodeKey;
        let s = app();
        let key = NodeKey::generate();
        let ip = Some("192.0.2.200".parse().unwrap());
        let body = br#"{"nickname":"sigtest","avatar":"face:z"}"#;
        let signed = |b: &[u8], method: &str| {
            let mut h = HeaderMap::new();
            h.insert(SIG_HEADER, key.meshkore_sig(method, PROFILE_PATH, b, unix_now()).parse().unwrap());
            h
        };
        let r = profile_put(State(s.clone()), ClientIp(ip), HeaderMap::new(), Bytes::from_static(body)).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "unsigned");
        let other_body = signed(br#"{"nickname":"other"}"#, "PUT");
        let r = profile_put(State(s.clone()), ClientIp(ip), other_body, Bytes::from_static(body)).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "signature of another body");
        let h = signed(body, "PUT");
        let r = profile_put(State(s.clone()), ClientIp(ip), h.clone(), Bytes::from_static(body)).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(PROFILES.get(&key.node_id()).unwrap().nickname, "sigtest");
        let r = profile_put(State(s.clone()), ClientIp(ip), h, Bytes::from_static(body)).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "replay");
        // A DELETE signature does not pass as a PUT, and deletes with its own.
        let del = signed(b"", "DELETE");
        let r = profile_put(State(s.clone()), ClientIp(ip), del.clone(), Bytes::from_static(body)).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        let r = profile_delete(ClientIp(ip), del, Bytes::new()).await;
        assert_eq!(r.status(), StatusCode::NO_CONTENT);
        assert!(PROFILES.get(&key.node_id()).is_none());
    }

    #[tokio::test]
    async fn profile_writes_are_counted_per_network_before_the_signature() {
        let ip = Some("198.51.100.77".parse().unwrap());
        for _ in 0..WRITES_PER_HOUR {
            let r = profile_delete(ClientIp(ip), HeaderMap::new(), Bytes::new()).await;
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        }
        let r = profile_delete(ClientIp(ip), HeaderMap::new(), Bytes::new()).await;
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
        // Another network still gets an answer about its signature.
        let r = profile_delete(ClientIp(Some("203.0.113.9".parse().unwrap())), HeaderMap::new(), Bytes::new()).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn the_admin_endpoint_needs_the_operator_bearer() {
        let body = Bytes::from_static(br#"{"profiles":[]}"#);
        assert_eq!(admin_put(HeaderMap::new(), body.clone()).await.status(), StatusCode::UNAUTHORIZED);
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, "Bearer not-the-token-at-all-xxxxxxxx".parse().unwrap());
        assert_eq!(admin_put(h, body).await.status(), StatusCode::UNAUTHORIZED);
    }
}
