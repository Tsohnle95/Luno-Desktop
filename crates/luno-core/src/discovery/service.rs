use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};
use unicode_normalization::UnicodeNormalization;

/// ListenBrainz Labs is unversioned. Keep the dependency (paths, parameters,
/// algorithm, response fields) isolated in this module.
const DEFAULT_BASE_URL: &str = "https://labs.api.listenbrainz.org/";
const ALGORITHM: &str =
    "session_based_days_7500_session_300_contribution_5_threshold_15_limit_50_skip_30_top_n_listeners_1000";
const USER_AGENT: &str = concat!(
    "LunoDesktop/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/Tsohnle95/Luno-Desktop)"
);
const MAX_CACHE: usize = 128;
const EMPTY_TTL_MS: u64 = 30 * 60 * 1_000;
const POSITIVE_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
const STALE_TTL_MS: u64 = 30 * 24 * 60 * 60 * 1_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recommendation {
    pub artist: String,
    pub title: String,
    pub match_score: f64,
    pub artwork_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryError {
    Request(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum DiscoveryResult {
    Success(Vec<Recommendation>),
    Error(DiscoveryError),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey(String);

#[derive(Debug, Clone)]
struct CacheEntry {
    tracks: Vec<Recommendation>,
    stored_at: u64,
}

type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// ListenBrainz Labs client. Successful results are cached with a bounded
/// stale window so a rate limit or a transient provider failure does not erase
/// recommendations the user can still use; a valid empty result is cached too.
pub struct DiscoveryService {
    artwork: Option<crate::discovery::artwork::ArtworkService>,
    base_url: String,
    client: Client,
    cache: HashMap<CacheKey, CacheEntry>,
    order: VecDeque<CacheKey>,
    next_request_at: Option<u64>,
    cooldown_until: Option<u64>,
    request_spacing: Duration,
    clock: Clock,
}

impl DiscoveryService {
    pub fn new() -> Self {
        let mut service = Self::with_base_url(DEFAULT_BASE_URL);
        service.artwork = Some(crate::discovery::artwork::ArtworkService::new());
        service.request_spacing = Duration::from_secs(1);
        service
    }

    /// Tests and headless fixtures use local servers and must not pace
    /// requests; production pacing is set by [`DiscoveryService::new`].
    pub fn with_base_url(base_url: impl Into<String>) -> Self {
        Self::with_base_url_and_clock(base_url, monotonic_clock())
    }

    pub(crate) fn with_base_url_and_clock(base_url: impl Into<String>, clock: Clock) -> Self {
        Self {
            artwork: None,
            base_url: base_url.into(),
            client: Client::builder()
                .timeout(Duration::from_secs(4))
                .build()
                .expect("discovery HTTP client"),
            cache: HashMap::new(),
            order: VecDeque::new(),
            next_request_at: None,
            cooldown_until: None,
            request_spacing: Duration::ZERO,
            clock,
        }
    }

    pub fn clear_cache(&mut self) {
        self.cache.clear();
        self.order.clear();
    }

    pub fn get_similar(
        &mut self,
        artist: &str,
        title: &str,
        limit: usize,
        library: &[Recommendation],
    ) -> DiscoveryResult {
        if limit == 0 {
            return DiscoveryResult::Success(Vec::new());
        }
        let artist = artist.trim();
        let title = title.trim();
        if artist.is_empty() || title.is_empty() {
            return DiscoveryResult::Success(Vec::new());
        }
        let key = CacheKey(recommendation_key(artist, title));
        let now = self.now();
        let cached = self.cache.get(&key).cloned();
        if let Some(entry) = &cached {
            let age = now.saturating_sub(entry.stored_at);
            let ttl = if entry.tracks.is_empty() {
                EMPTY_TTL_MS
            } else {
                POSITIVE_TTL_MS
            };
            if age < ttl {
                self.touch(&key);
                let mut items = Self::present(entry.tracks.clone(), library, artist, title, limit);
                self.resolve_missing_artwork(&mut items);
                return DiscoveryResult::Success(items);
            }
        }

        match self.fetch(artist, &recording_lookup_title(title), &key.0) {
            Ok(tracks) => {
                self.store(key, tracks.clone(), now);
                let mut items = Self::present(tracks, library, artist, title, limit);
                self.resolve_missing_artwork(&mut items);
                DiscoveryResult::Success(items)
            }
            Err(error) => {
                if let Some(entry) = cached {
                    let age = now.saturating_sub(entry.stored_at);
                    if !entry.tracks.is_empty() && age < STALE_TTL_MS {
                        let mut items = Self::present(entry.tracks, library, artist, title, limit);
                        self.resolve_missing_artwork(&mut items);
                        return DiscoveryResult::Success(items);
                    }
                }
                DiscoveryResult::Error(error)
            }
        }
    }

    fn fetch(
        &mut self,
        artist: &str,
        title: &str,
        key: &str,
    ) -> Result<Vec<Recommendation>, DiscoveryError> {
        let matches = self.query(
            "acr-lookup",
            &[("artist_credit_name", artist), ("recording_name", title)],
        )?;
        let rows = matches
            .as_array()
            .ok_or_else(|| DiscoveryError::Request("invalid acr-lookup response".into()))?;
        let mut ids = Vec::new();
        for row in rows {
            let row = row_object(row)?;
            let candidate_artist = required_text(row, "artist_credit_name")?;
            let candidate_title = required_text(row, "recording_name")?;
            let id = required_mbid(row, "recording_mbid")?;
            if recommendation_key(&candidate_artist, &candidate_title) == key && !ids.contains(&id)
            {
                ids.push(id);
            }
        }
        // A missing or ambiguous recording identity is a valid empty result,
        // not an outage.
        if ids.len() != 1 {
            return Ok(Vec::new());
        }
        let seed = ids.remove(0);

        let similar = self.query(
            "similar-recordings",
            &[("recording_mbids", seed.as_str()), ("algorithm", ALGORITHM)],
        )?;
        let rows = similar
            .as_array()
            .ok_or_else(|| DiscoveryError::Request("invalid similar-recordings response".into()))?;
        let mut tracks = Vec::with_capacity(rows.len());
        for row in rows {
            let row = row_object(row)?;
            let reference = required_mbid(row, "reference_mbid")?;
            if reference != seed {
                return Err(DiscoveryError::Request(
                    "unexpected reference recording".into(),
                ));
            }
            let id = required_mbid(row, "recording_mbid")?;
            if id == seed {
                continue;
            }
            let candidate_artist = required_text(row, "artist_credit_name")?;
            let candidate_title = required_text(row, "recording_name")?;
            tracks.push(Recommendation {
                artist: candidate_artist,
                title: candidate_title,
                match_score: row
                    .get("score")
                    .and_then(|value| value.as_f64())
                    .unwrap_or(0.0),
                artwork_url: cover_art_url(row),
            });
        }
        // Labs returns an unbounded affinity score, while the discovery
        // contract (and every shell) expects a 0..1 match value. Normalize
        // against the strongest neighbor in this response.
        let strongest = tracks
            .iter()
            .map(|track| track.match_score)
            .fold(0.0, f64::max);
        if strongest > 0.0 {
            for track in &mut tracks {
                track.match_score = (track.match_score / strongest).clamp(0.0, 1.0);
            }
        }
        Ok(tracks)
    }

    fn present(
        items: Vec<Recommendation>,
        library: &[Recommendation],
        seed_artist: &str,
        seed_title: &str,
        limit: usize,
    ) -> Vec<Recommendation> {
        let mut known: HashSet<String> = library
            .iter()
            .map(|item| recommendation_key(&item.artist, &item.title))
            .collect();
        known.insert(recommendation_key(seed_artist, seed_title));
        let mut seen = HashSet::new();
        items
            .into_iter()
            .filter(|item| {
                let key = recommendation_key(&item.artist, &item.title);
                !known.contains(&key) && seen.insert(key)
            })
            .take(limit)
            .collect()
    }

    fn resolve_missing_artwork(&mut self, items: &mut [Recommendation]) {
        if let Some(artwork) = self.artwork.as_mut() {
            artwork.resolve_missing(items);
        }
    }

    fn query(
        &mut self,
        dataset: &str,
        params: &[(&str, &str)],
    ) -> Result<serde_json::Value, DiscoveryError> {
        let now = self.now();
        if let Some(until) = self.cooldown_until {
            if until > now {
                return Err(DiscoveryError::Request(
                    "ListenBrainz Labs is cooling down".into(),
                ));
            }
            self.cooldown_until = None;
        }
        if let Some(next) = self.next_request_at {
            if next > now {
                std::thread::sleep(Duration::from_millis(next - now));
            }
        }
        self.next_request_at = Some(
            self.now()
                .saturating_add(self.request_spacing.as_millis() as u64),
        );

        let endpoint = format!("{}/{dataset}/json", self.base_url.trim_end_matches('/'));
        let response = self
            .client
            .get(endpoint)
            .query(params)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .send()
            .map_err(|error| DiscoveryError::Request(format!("ListenBrainz request: {error}")))?;
        let status = response.status();
        let retry_after = header_u64(&response, "retry-after");
        let reset_in = header_u64(&response, "x-ratelimit-reset-in");
        let exhausted = response
            .headers()
            .get("x-ratelimit-remaining")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.trim() == "0");
        let body = response
            .text()
            .map_err(|error| DiscoveryError::Request(format!("ListenBrainz response: {error}")))?;
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS
            || status == reqwest::StatusCode::SERVICE_UNAVAILABLE
            || exhausted
        {
            let wait_seconds = retry_after.or(reset_in).unwrap_or(30).clamp(1, 86_400);
            self.cooldown_until = Some(self.now().saturating_add(wait_seconds * 1_000));
        }
        if !status.is_success() {
            return Err(DiscoveryError::Request(format!(
                "ListenBrainz Labs HTTP {status}"
            )));
        }
        serde_json::from_str(&body).map_err(|error| {
            DiscoveryError::Request(format!("invalid ListenBrainz response: {error}"))
        })
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    fn touch(&mut self, key: &CacheKey) {
        self.order.retain(|cached| cached != key);
        self.order.push_back(key.clone());
    }

    fn store(&mut self, key: CacheKey, tracks: Vec<Recommendation>, now: u64) {
        if let Some(entry) = self.cache.get_mut(&key) {
            entry.tracks = tracks;
            entry.stored_at = now;
            self.touch(&key);
            return;
        }
        if self.cache.len() >= MAX_CACHE {
            if let Some(oldest) = self.order.pop_front() {
                self.cache.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.cache.insert(
            key,
            CacheEntry {
                tracks,
                stored_at: now,
            },
        );
    }
}

fn monotonic_clock() -> Clock {
    let started = Instant::now();
    Arc::new(move || started.elapsed().as_millis().min(u64::MAX as u128) as u64)
}

fn row_object(
    value: &serde_json::Value,
) -> Result<&serde_json::Map<String, serde_json::Value>, DiscoveryError> {
    value
        .as_object()
        .ok_or_else(|| DiscoveryError::Request("invalid ListenBrainz row".into()))
}

fn required_text(
    row: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<String, DiscoveryError> {
    row.get(key)
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| DiscoveryError::Request(format!("missing {key} in ListenBrainz response")))
}

fn required_mbid(
    row: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<String, DiscoveryError> {
    let value = required_text(row, key)?;
    if is_mbid(&value) {
        Ok(value)
    } else {
        Err(DiscoveryError::Request(format!(
            "invalid {key} in ListenBrainz response"
        )))
    }
}

fn is_mbid(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn cover_art_url(row: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    let release = row
        .get("caa_release_mbid")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| is_mbid(value))?;
    let image = match row.get("caa_id")? {
        serde_json::Value::Number(number) => number.as_u64()?,
        serde_json::Value::String(text) => text.trim().parse().ok()?,
        _ => return None,
    };
    (image > 0).then(|| format!("https://coverartarchive.org/release/{release}/{image}-250"))
}

fn header_u64(response: &reqwest::blocking::Response, name: &str) -> Option<u64> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse().ok())
}

/// The display title can carry a source-upload label that names the video,
/// not the recording. It must not change lookup identity or version text such
/// as "(Live)".
pub fn recording_lookup_title(title: &str) -> String {
    let trimmed = title.trim();
    let stripped = strip_video_suffix(trimmed)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(trimmed);
    stripped.to_owned()
}

fn strip_video_suffix(title: &str) -> Option<&str> {
    let open = if title.ends_with(')') {
        '('
    } else if title.ends_with(']') {
        '['
    } else {
        return strip_separator_suffix(title);
    };
    let start = title.rfind(open)?;
    if !is_video_label(&title[start + 1..title.len() - 1]) {
        return None;
    }
    Some(&title[..start])
}

fn strip_separator_suffix(title: &str) -> Option<&str> {
    for separator in [" - ", " – ", " — "] {
        if let Some(index) = title.rfind(separator) {
            if is_video_label(&title[index + separator.len()..]) {
                return Some(&title[..index]);
            }
        }
    }
    None
}

fn is_video_label(label: &str) -> bool {
    let label = label.trim().to_lowercase();
    matches!(
        label.as_str(),
        "official video"
            | "official music video"
            | "official audio"
            | "official lyric video"
            | "lyric video"
            | "lyrics"
            | "official visualiser"
            | "official visualizer"
    )
}

fn normalize_recommendation_part(value: &str) -> String {
    let mut normalized = String::with_capacity(value.len());
    for character in value
        .nfkd()
        .filter(|character| !unicode_normalization::char::is_combining_mark(*character))
    {
        if character.is_alphanumeric() {
            for character in character.to_lowercase() {
                normalized.push(character);
            }
        } else if !normalized.ends_with(' ') {
            normalized.push(' ');
        }
    }
    normalized.trim().to_owned()
}

/// Identity used to validate the seed lookup and filter local tracks. Upload
/// labels are ignored, but remix/live/version text stays part of the key.
pub fn recommendation_key(artist: &str, title: &str) -> String {
    format!(
        "{}|{}",
        normalize_recommendation_part(artist),
        normalize_recommendation_part(&recording_lookup_title(title))
    )
}

/// Stable local-artwork assignment. Kept separate from provider identity so
/// existing generated covers do not change when lookup matching evolves.
pub fn normalized_key(artist: &str, title: &str) -> String {
    let normalize = |value: &str| {
        value
            .nfkd()
            .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    format!("{}|{}", normalize(artist), normalize(title))
}

pub fn deduplicate(items: Vec<Recommendation>) -> Vec<Recommendation> {
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter(|item| seen.insert(recommendation_key(&item.artist, &item.title)))
        .collect()
}

pub fn filter_recommendations(
    items: Vec<Recommendation>,
    library: &[Recommendation],
) -> Vec<Recommendation> {
    let known: HashSet<_> = library
        .iter()
        .map(|item| recommendation_key(&item.artist, &item.title))
        .collect();
    deduplicate(items)
        .into_iter()
        .filter(|item| !known.contains(&recommendation_key(&item.artist, &item.title)))
        .collect()
}

#[cfg(test)]
mod discovery_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    const SEED: &str = "8a49dba0-253a-4535-b87f-78bb035336ce";
    const RELEASE: &str = "6e512ec0-1316-4abb-b6b6-07dbd8b005ed";

    fn start_mock_server(responses: Vec<(String, String)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let addr = listener.local_addr().unwrap();
        let responses = Arc::new(Mutex::new(responses));
        thread::spawn(move || {
            for stream in listener.incoming().take(12) {
                let mut stream = stream.unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]);
                let mut response_body = r#"[]"#.to_string();
                {
                    let mut lock = responses.lock().unwrap();
                    if !lock.is_empty() {
                        let (needle, body) = lock.remove(0);
                        if request.contains(&needle) {
                            response_body = body;
                        } else {
                            lock.insert(0, (needle, body));
                        }
                    }
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    response_body.len(),
                    response_body
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        format!("http://{addr}/")
    }

    fn seed_body(title: &str) -> String {
        serde_json::json!([{"recording_mbid": SEED, "artist_credit_name": "Portishead", "recording_name": title}]).to_string()
    }

    fn candidates_body() -> String {
        serde_json::json!([
            {"recording_mbid": SEED, "reference_mbid": SEED},
            {"recording_mbid": "f3bba4cd-8018-468b-902e-bc8f029593e5", "reference_mbid": SEED,
             "recording_name": "Teardrop", "artist_credit_name": "Massive Attack",
             "caa_id": 1220306, "caa_release_mbid": RELEASE, "score": 350},
            {"recording_mbid": "0e6871fc-d16f-4cc8-86fc-c8d368f906d4", "reference_mbid": SEED,
             "recording_name": "In the Waiting Line", "artist_credit_name": "Zero 7",
             "caa_id": null, "caa_release_mbid": null, "score": 153}
        ])
        .to_string()
    }

    #[test]
    fn resolves_seed_and_returns_ranked_candidates_with_cover_art_archive_artwork() {
        let server = start_mock_server(vec![
            ("acr-lookup".into(), seed_body("Roads")),
            ("similar-recordings".into(), candidates_body()),
        ]);
        let mut service = DiscoveryService::with_base_url(server);
        let result = service.get_similar("  Portishead ", "Roads", 20, &[]);
        let DiscoveryResult::Success(items) = result else {
            panic!("discovery failed")
        };
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].artist, "Massive Attack");
        assert_eq!(items[0].title, "Teardrop");
        assert_eq!(items[0].match_score, 1.0);
        assert_eq!(items[0].artwork_url.as_deref(), Some("https://coverartarchive.org/release/6e512ec0-1316-4abb-b6b6-07dbd8b005ed/1220306-250"));
        assert_eq!(items[1].title, "In the Waiting Line");
        assert!((items[1].match_score - 153.0 / 350.0).abs() < 1e-9);
        assert_eq!(items[1].artwork_url, None);
    }

    #[test]
    fn ignores_an_upload_label_but_preserves_the_recording_version() {
        let server = start_mock_server(vec![
            ("acr-lookup".into(), seed_body("Roads (Live)")),
            ("similar-recordings".into(), "[]".into()),
        ]);
        let mut service = DiscoveryService::with_base_url(server);
        assert_eq!(
            service.get_similar("Portishead", "Roads (Live) [Official Music Video]", 20, &[]),
            DiscoveryResult::Success(vec![])
        );
    }

    #[test]
    fn rejects_a_wrong_recording_and_caches_the_empty_result() {
        let server = start_mock_server(vec![(
            "acr-lookup".into(),
            serde_json::json!([{"recording_mbid": SEED, "artist_credit_name": "Portishead", "recording_name": "Roads (Live)"}]).to_string(),
        )]);
        let mut service = DiscoveryService::with_base_url(server);
        assert_eq!(
            service.get_similar("Portishead", "Roads", 20, &[]),
            DiscoveryResult::Success(vec![])
        );
        assert_eq!(
            service.get_similar("Portishead", "Roads", 20, &[]),
            DiscoveryResult::Success(vec![])
        );
        assert_eq!(service.cache.len(), 1);
    }

    #[test]
    fn malformed_similarity_response_is_retryable_and_not_cached() {
        let server = start_mock_server(vec![
            ("acr-lookup".into(), seed_body("Roads")),
            ("similar-recordings".into(), "[{}]".into()),
        ]);
        let mut service = DiscoveryService::with_base_url(server);
        let result = service.get_similar("Portishead", "Roads", 20, &[]);
        assert!(matches!(
            result,
            DiscoveryResult::Error(DiscoveryError::Request(_))
        ));
        assert!(service.cache.is_empty());
    }

    #[test]
    fn library_and_seed_are_filtered_before_the_limit_is_applied() {
        let server = start_mock_server(vec![
            ("acr-lookup".into(), seed_body("Roads")),
            ("similar-recordings".into(), candidates_body()),
        ]);
        let mut service = DiscoveryService::with_base_url(server);
        let library = vec![Recommendation {
            artist: "Massive Attack".into(),
            title: "Teardrop".into(),
            match_score: 0.0,
            artwork_url: None,
        }];
        let result = service.get_similar("Portishead", "Roads", 1, &library);
        assert!(
            matches!(result, DiscoveryResult::Success(items) if items.len() == 1 && items[0].title == "In the Waiting Line")
        );
    }

    #[test]
    fn rate_limit_uses_stale_results_and_honors_the_cooldown() {
        let now = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let clock = {
            let now = now.clone();
            Arc::new(move || now.load(std::sync::atomic::Ordering::SeqCst)) as Clock
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            for body in [seed_body("Roads"), candidates_body()] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            }
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let _ = write!(stream, "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 5\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let body = "[]";
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        });
        let mut service =
            DiscoveryService::with_base_url_and_clock(format!("http://{address}/"), clock);
        let cached = service.get_similar("Portishead", "Roads", 20, &[]);
        assert!(matches!(cached, DiscoveryResult::Success(ref items) if items.len() == 2));
        now.store(
            8 * 24 * 60 * 60 * 1_000,
            std::sync::atomic::Ordering::SeqCst,
        );
        assert_eq!(service.get_similar("Portishead", "Roads", 20, &[]), cached);
        assert!(matches!(
            service.get_similar("New Artist", "New Song", 20, &[]),
            DiscoveryResult::Error(DiscoveryError::Request(_))
        ));
        now.fetch_add(5_000, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            service.get_similar("New Artist", "New Song", 20, &[]),
            DiscoveryResult::Success(vec![])
        );
    }

    #[test]
    fn upload_labels_and_version_text_normalize_predictably() {
        assert_eq!(
            recording_lookup_title("Roads (Official Music Video)"),
            "Roads"
        );
        assert_eq!(
            recording_lookup_title("Roads (Live) [Official Audio]"),
            "Roads (Live)"
        );
        assert_eq!(recording_lookup_title("Roads - Official Video"), "Roads");
        assert_eq!(recording_lookup_title("Roads (Live)"), "Roads (Live)");
        assert_eq!(
            recommendation_key("PORTÍSHEAD", "Roads"),
            recommendation_key("Portishead", "roads")
        );
        assert_ne!(
            recommendation_key("Portishead", "Roads (Live)"),
            recommendation_key("Portishead", "Roads")
        );
    }
}
