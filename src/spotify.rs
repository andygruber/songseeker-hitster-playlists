use crate::csv_parser::read_csv;
use crate::record::Record;
use crate::song::Song;
use log::{debug, info, warn};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::BufReader;
use std::process::Command;
use std::str::FromStr;
use std::time::{Duration, Instant};

#[derive(Debug, Deserialize, Serialize)]
pub struct Spotify {
    pub updated_on: i64,
    pub gamesets: Vec<SpotifyGameset>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct SpotifyGameset {
    pub sku: String,
    pub gameset_data: SpotifyGamesetData,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct SpotifyGamesetData {
    pub gameset_language: String,
    pub gameset_name: String,
    pub cards: Vec<SpotifyCard>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct SpotifyCard {
    #[serde(rename = "CardNumber", deserialize_with = "deserialize_number_from_string")]
    pub card_number: u32,
    #[serde(rename = "Spotify")]
    pub spotify_id: String,
    #[serde(rename = "ArtistType")]
    pub artist_type: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ApiTrack {
    pub spotify_id: String,
    pub title: String,
    pub artist: String,
    pub isrc: String,
    pub release_year: Option<u16>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct VideoMatch {
    pub id: String,
    pub title: String,
    pub url: String,
}

fn deserialize_number_from_string<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: Deserializer<'de>,
{
    let s = String::deserialize(deserializer)?;
    u32::from_str(&s).map_err(serde::de::Error::custom)
}

impl SpotifyGamesetData {
    pub fn guess_country_code(&self) -> String {
        let lang = self.gameset_language.trim().to_lowercase();

        let code = match lang.as_str() {
            "hungary" => "hu",
            "poland" | "polands" => "pl",
            "spain" => "es",
            "canada" => "ca",
            "baltics" => "baltics",
            "united kingdom" => "gb",
            "croatia" => "hr",
            "israel" => "il",
            "brazil" => "br",
            "mexico" => "mx",
            "peru" => "pe",
            "france" => "fr",
            "germany" => "de",
            "chile" => "cl",
            "belgium" => "be",
            "new zealand" => "nz",
            "italy" => "it",
            "korea" => "kr",
            "australia" => "au",
            "netherlands" => "nl",
            "united states of america" | "us" | "usa" => "us",
            "nordics" => "nordics",
            "japan" => "jp",
            "argentina" => "ar",
            "switzerland" => "ch",
            "iceland" => "is",
            "taiwan" => "tw",
            "hong kong" => "hk",
            "portugal" => "pt",
            "romania" => "ro",
            "czechia" | "czechia/slovakia" => "cz",
            "slovakia" => "sk",
            "philipinnes" | "philippines" => "ph",
            "greece" => "gr",
            "lebanon" => "lb",
            "austria" => "at",
            "denmark" => "dk",
            "norway" => "no",
            "finland" => "fi",
            "sweden" => "se",
            "global" => "global",
            _ => {
                debug!("Unknown country: {:?}", lang);
                return lang;
            }
        };

        code.to_string()
    }
}

impl SpotifyGameset {
    pub fn filename(&self) -> String {
        let country_code = self.gameset_data.guess_country_code();
        if self.gameset_data.gameset_name == "Hitster Original" {
            format!("hitster-{}.csv", country_code)
        } else {
            format!("hitster-{}-{}.csv", country_code, self.sku)
        }
    }

    pub fn display_name(&self) -> String {
        self.gameset_data.gameset_name.clone()
    }
}

#[derive(Debug, Clone)]
pub struct SetUpdate<'a> {
    pub gameset: &'a SpotifyGameset,
    pub existing_cards: usize,
    pub missing_cards: Vec<u32>,
    pub extra_cards: Vec<u32>,
}

impl Spotify {
    pub fn from_json(file_path: &str) -> Result<Self, Box<dyn std::error::Error>> {
        debug!("Reading JSON from {}", file_path);
        let file = File::open(file_path)?;
        let reader = BufReader::new(file);
        let spotify: Self = serde_json::from_reader(reader)?;
        debug!("Successfully parsed {} gamesets from {}", spotify.gamesets.len(), file_path);
        Ok(spotify)
    }

    /// Returns new sets (not in `existing_sets`) and existing sets whose
    /// card numbers differ from `spotify.json`.
    pub fn find_changes(
        &self,
        existing_sets: &[Record],
        folder: &str,
    ) -> (Vec<&SpotifyGameset>, Vec<SetUpdate<'_>>) {
        let existing_files: HashSet<&str> = existing_sets.iter().map(|r| r.file.as_str()).collect();
        let mut new_sets = Vec::new();
        let mut updated_sets = Vec::new();

        for gs in &self.gamesets {
            let filename = gs.filename();
            if !existing_files.contains(filename.as_str()) {
                new_sets.push(gs);
                continue;
            }

            let path = format!("{}/{}", folder.trim_end_matches('/'), filename);
            let Ok(songs) = read_csv::<Song>(&path) else {
                continue;
            };

            let csv_numbers: HashSet<u32> = songs.iter().map(|s| s.number).collect();
            let json_numbers: HashSet<u32> =
                gs.gameset_data.cards.iter().map(|c| c.card_number).collect();

            let mut missing_cards: Vec<u32> = json_numbers
                .difference(&csv_numbers)
                .copied()
                .collect();
            let mut extra_cards: Vec<u32> = csv_numbers
                .difference(&json_numbers)
                .copied()
                .collect();

            if !missing_cards.is_empty() || !extra_cards.is_empty() {
                missing_cards.sort_unstable();
                extra_cards.sort_unstable();
                updated_sets.push(SetUpdate {
                    gameset: gs,
                    existing_cards: songs.len(),
                    missing_cards,
                    extra_cards,
                });
            }
        }

        (new_sets, updated_sets)
    }

    /// Detects new and updated sets in `spotify.json`, fetches missing track
    /// metadata using `SPOTIFY_API_URL`, resolves YouTube links via `yt-dlp`,
    /// writes/updates playlist CSVs in `output_folder`, and updates `playlists_csv`.
    pub async fn sync_new_sets(
        &self,
        playlists_csv: &str,
        output_folder: &str,
    ) -> Result<usize, Box<dyn std::error::Error>> {
        let mut existing_sets = Record::get_sets(playlists_csv)?;
        let (new_sets, updated_sets) = self.find_changes(&existing_sets, output_folder);
        let updatable_sets: Vec<&SetUpdate<'_>> = updated_sets
            .iter()
            .filter(|u| !u.missing_cards.is_empty())
            .collect();

        if new_sets.is_empty() && updatable_sets.is_empty() {
            info!("No new sets or missing cards found in spotify.json");
            return Ok(0);
        }

        dotenv::dotenv().ok();
        let api_base = std::env::var("SPOTIFY_API_URL")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()?;

        let mut official = OfficialSpotify::from_env(client.clone());

        if api_base.is_none() && official.is_none() {
            return Err(
                "Set SPOTIFY_API_URL or both SPOTIFY_CLIENT_ID and SPOTIFY_CLIENT_SECRET in .env"
                    .into(),
            );
        }

        info!(
            "Found {} new set(s) and {} set(s) with missing cards in spotify.json",
            new_sets.len(),
            updatable_sets.len()
        );
        std::fs::create_dir_all(output_folder)?;

        let mut proxy_blocked = false;
        let mut track_cache: HashMap<String, Option<ApiTrack>> = HashMap::new();
        let mut video_cache: HashMap<String, Option<VideoMatch>> = HashMap::new();
        let mut added = 0usize;

        for gameset in new_sets {
            let filename = gameset.filename();
            let game_name = gameset.display_name();
            let path = format!("{}/{}", output_folder.trim_end_matches('/'), filename);

            info!(
                "Adding new set: {} -> {} ({} cards)",
                game_name,
                filename,
                gameset.gameset_data.cards.len()
            );

            let songs = resolve_cards(
                &client,
                api_base.as_deref(),
                &mut proxy_blocked,
                official.as_mut(),
                &gameset.gameset_data.cards,
                &mut track_cache,
                &mut video_cache,
            )
            .await;

            let mut wtr = csv::Writer::from_path(&path)?;
            for song in &songs {
                wtr.serialize(song)?;
            }
            wtr.flush()?;

            existing_sets.push(Record {
                file: filename,
                game: game_name,
            });
            added += 1;
        }

        for update in updatable_sets {
            let filename = update.gameset.filename();
            let path = format!("{}/{}", output_folder.trim_end_matches('/'), filename);
            let missing_set: HashSet<u32> = update.missing_cards.iter().copied().collect();
            let missing_cards: Vec<&SpotifyCard> = update
                .gameset
                .gameset_data
                .cards
                .iter()
                .filter(|c| missing_set.contains(&c.card_number))
                .collect();

            info!(
                "Updating set: {} (+{} missing card(s))",
                filename,
                missing_cards.len()
            );

            let mut songs = read_csv::<Song>(&path)?;
            let new_songs = resolve_cards_refs(
                &client,
                api_base.as_deref(),
                &mut proxy_blocked,
                official.as_mut(),
                &missing_cards,
                &mut track_cache,
                &mut video_cache,
            )
            .await;

            if !new_songs.is_empty() {
                songs.extend(new_songs);
                songs.sort_by_key(|s| s.number);

                let mut wtr = csv::Writer::from_path(&path)?;
                for song in &songs {
                    wtr.serialize(song)?;
                }
                wtr.flush()?;
            }
        }

        if added > 0 {
            let mut list_wtr = csv::Writer::from_path(playlists_csv)?;
            for record in &existing_sets {
                list_wtr.serialize(record)?;
            }
            list_wtr.flush()?;
            info!("Added {added} new set(s) to {playlists_csv}");
        }

        Ok(added)
    }
}

struct OfficialSpotify {
    client: reqwest::Client,
    client_id: String,
    client_secret: String,
    access_token: Option<String>,
    min_interval: Duration,
    last_request: Option<Instant>,
    quota_exceeded: bool,
}

impl OfficialSpotify {
    fn from_env(client: reqwest::Client) -> Option<Self> {
        let client_id = std::env::var("SPOTIFY_CLIENT_ID")
            .ok()
            .filter(|s| !s.trim().is_empty())?;
        let client_secret = std::env::var("SPOTIFY_CLIENT_SECRET")
            .ok()
            .filter(|s| !s.trim().is_empty())?;
        let rate_ms: u64 = std::env::var("SPOTIFY_RATE_LIMIT_MS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(250);

        Some(Self {
            client,
            client_id,
            client_secret,
            access_token: None,
            min_interval: Duration::from_millis(rate_ms),
            last_request: None,
            quota_exceeded: false,
        })
    }

    async fn wait_rate_limit(&mut self) {
        if let Some(last) = self.last_request {
            let elapsed = last.elapsed();
            if elapsed < self.min_interval {
                tokio::time::sleep(self.min_interval - elapsed).await;
            }
        }
        self.last_request = Some(Instant::now());
    }

    async fn ensure_token(&mut self) -> Result<String, String> {
        if let Some(token) = &self.access_token {
            return Ok(token.clone());
        }

        self.wait_rate_limit().await;
        let resp = self
            .client
            .post("https://accounts.spotify.com/api/token")
            .basic_auth(&self.client_id, Some(&self.client_secret))
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body("grant_type=client_credentials")
            .send()
            .await
            .map_err(|e| format!("token request failed: {e}"))?;

        let status = resp.status();
        if !status.is_success() {
            return Err(format!("token HTTP {status}"));
        }

        let json: Value = resp
            .json()
            .await
            .map_err(|e| format!("invalid token JSON: {e}"))?;
        let token = json
            .get("access_token")
            .and_then(|v| v.as_str())
            .ok_or("missing access_token in Spotify response")?
            .to_string();

        self.access_token = Some(token.clone());
        Ok(token)
    }

    async fn fetch_tracks_batch(&mut self, ids: &[String]) -> Result<HashMap<String, ApiTrack>, String> {
        if self.quota_exceeded {
            return Err("official Spotify API quota exceeded earlier in this run".into());
        }

        let mut results = HashMap::new();

        for chunk in ids.chunks(50) {
            let ids_param = chunk.join(",");
            let url = format!("https://api.spotify.com/v1/tracks?ids={ids_param}");

            for attempt in 0..=3 {
                let token = self.ensure_token().await?;
                self.wait_rate_limit().await;

                let resp = self
                    .client
                    .get(&url)
                    .bearer_auth(&token)
                    .send()
                    .await
                    .map_err(|e| format!("official Spotify request failed: {e}"))?;

                let status = resp.status();
                if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                    let retry_after = resp
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse::<u64>().ok());
                    let body: Value = resp.json().await.unwrap_or(Value::Null);
                    let reason = body
                        .get("error")
                        .and_then(|e| e.get("reason"))
                        .and_then(|r| r.as_str());

                    if reason == Some("QUOTA_EXCEEDED") {
                        self.quota_exceeded = true;
                        let wait_hint = retry_after
                            .map(|s| format!("Retry-After: {s}s"))
                            .unwrap_or_else(|| "no Retry-After header".into());
                        return Err(format!(
                            "official Spotify QUOTA_EXCEEDED ({wait_hint}); stopping retries"
                        ));
                    }

                    if attempt >= 3 {
                        return Err(format!(
                            "official Spotify rate limited: retries exhausted (Retry-After: {:?})",
                            retry_after
                        ));
                    }

                    let delay = retry_after.unwrap_or(1).min(30);
                    warn!(
                        "Official Spotify API rate-limited (429), retrying in {}s (attempt {}/3)",
                        delay,
                        attempt + 1
                    );
                    tokio::time::sleep(Duration::from_secs(delay)).await;
                    continue;
                }

                if status == reqwest::StatusCode::UNAUTHORIZED {
                    self.access_token = None;
                    continue;
                }

                if !status.is_success() {
                    return Err(format!("official Spotify HTTP {status}"));
                }

                let json: Value = resp
                    .json()
                    .await
                    .map_err(|e| format!("invalid official Spotify JSON: {e}"))?;

                if let Some(tracks) = json.get("tracks").and_then(|v| v.as_array()) {
                    for track_val in tracks {
                        if track_val.is_null() {
                            continue;
                        }
                        if let Ok(track) = parse_track_json(track_val) {
                            results.insert(track.spotify_id.clone(), track);
                        }
                    }
                }
                break;
            }
        }

        Ok(results)
    }
}

async fn resolve_cards(
    client: &reqwest::Client,
    api_base: Option<&str>,
    proxy_blocked: &mut bool,
    official: Option<&mut OfficialSpotify>,
    cards: &[SpotifyCard],
    track_cache: &mut HashMap<String, Option<ApiTrack>>,
    video_cache: &mut HashMap<String, Option<VideoMatch>>,
) -> Vec<Song> {
    let refs: Vec<&SpotifyCard> = cards.iter().collect();
    resolve_cards_refs(
        client,
        api_base,
        proxy_blocked,
        official,
        &refs,
        track_cache,
        video_cache,
    )
    .await
}

async fn resolve_cards_refs(
    client: &reqwest::Client,
    api_base: Option<&str>,
    proxy_blocked: &mut bool,
    official: Option<&mut OfficialSpotify>,
    cards: &[&SpotifyCard],
    track_cache: &mut HashMap<String, Option<ApiTrack>>,
    video_cache: &mut HashMap<String, Option<VideoMatch>>,
) -> Vec<Song> {
    // 1. Try primary proxy API for uncached IDs (unless skipped or already 403-blocked)
    let mut fallback_ids: Vec<String> = Vec::new();
    let mut seen_fallback: HashSet<String> = HashSet::new();

    for card in cards {
        if track_cache.contains_key(&card.spotify_id) {
            continue;
        }

        let mut resolved = false;
        if let Some(base) = api_base {
            if !*proxy_blocked {
                match fetch_track(client, base, &card.spotify_id).await {
                    Ok(t) => {
                        track_cache.insert(card.spotify_id.clone(), Some(t));
                        resolved = true;
                    }
                    Err(e) => {
                        if e.contains("HTTP 403") {
                            warn!(
                                "Primary Spotify API returned 403 Forbidden; switching to fallback for remaining requests"
                            );
                            *proxy_blocked = true;
                        } else {
                            warn!(
                                "Primary API failed for Spotify ID {} (card #{}): {}",
                                card.spotify_id, card.card_number, e
                            );
                        }
                    }
                }
            }
        }

        if !resolved && seen_fallback.insert(card.spotify_id.clone()) {
            fallback_ids.push(card.spotify_id.clone());
        }
    }

    // 2. Batch-fetch any unresolved IDs via the rate-limited official Spotify API fallback
    if !fallback_ids.is_empty() {
        if let Some(official_client) = official {
            info!(
                "Falling back to official Spotify API for {} track(s)",
                fallback_ids.len()
            );
            match official_client.fetch_tracks_batch(&fallback_ids).await {
                Ok(found) => {
                    for id in fallback_ids {
                        let entry = found.get(&id).cloned();
                        if entry.is_none() {
                            warn!("Official Spotify API did not return track {}", id);
                        }
                        track_cache.insert(id, entry);
                    }
                }
                Err(e) => {
                    warn!("Official Spotify API fallback failed: {}", e);
                    for id in fallback_ids {
                        track_cache.insert(id, None);
                    }
                }
            }
        } else {
            for id in fallback_ids {
                track_cache.insert(id, None);
            }
        }
    }

    // 3. Resolve YouTube links and build Song rows
    let mut songs = Vec::new();
    for card in cards {
        let Some(track) = track_cache.get(&card.spotify_id).and_then(|t| t.clone()) else {
            continue;
        };

        let cache_key = if track.isrc != "null" && !track.isrc.is_empty() {
            track.isrc.clone()
        } else {
            format!("{} - {}", track.artist, track.title)
        };

        let video = if let Some(cached) = video_cache.get(&cache_key) {
            cached.clone()
        } else {
            let found = search_youtube(&track);
            video_cache.insert(cache_key, found.clone());
            found
        };

        let Some(video) = video else {
            warn!(
                "No YouTube match for {} - {} (card #{})",
                track.artist, track.title, card.card_number
            );
            continue;
        };

        let mut song = Song {
            number: card.card_number,
            title: track.title,
            artist: track.artist,
            year: track.release_year.unwrap_or(0),
            url: video.url,
            hashed: String::new(),
            youtube_title: video.title,
        };
        song.refresh_hash();
        songs.push(song);
    }
    songs
}

async fn fetch_track(
    client: &reqwest::Client,
    api_base: &str,
    spotify_id: &str,
) -> Result<ApiTrack, String> {
    let url = format!("{}/{}", api_base, spotify_id);
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;

    let status = resp.status();
    if !status.is_success() {
        return Err(format!("HTTP {status} from {url}"));
    }

    let json: Value = resp
        .json()
        .await
        .map_err(|e| format!("invalid JSON: {e}"))?;

    parse_track_json(&json)
}

fn parse_track_json(json: &Value) -> Result<ApiTrack, String> {
    Ok(ApiTrack {
        spotify_id: json
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or("missing 'id' field")?
            .to_string(),
        title: json
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or("missing 'name' field")?
            .to_string(),
        artist: json
            .get("artists")
            .and_then(|v| v.as_array())
            .ok_or("missing 'artists' array")?
            .iter()
            .filter_map(|artist| artist.get("name")?.as_str())
            .collect::<Vec<_>>()
            .join(" - "),
        isrc: json
            .get("external_ids")
            .and_then(|v| v.get("isrc"))
            .and_then(|v| v.as_str())
            .unwrap_or("null")
            .to_string(),
        release_year: json
            .get("album")
            .and_then(|v| v.get("release_date"))
            .and_then(|v| v.as_str())
            .and_then(|s| s.get(0..4))
            .and_then(|y| y.parse::<u16>().ok()),
    })
}

pub fn search_youtube(track: &ApiTrack) -> Option<VideoMatch> {
    if track.isrc != "null" && !track.isrc.is_empty() {
        if let Some(hit) = run_yt_dlp_search(&format!("ytsearch1:\"{}\"", track.isrc)) {
            return Some(hit);
        }
    }

    run_yt_dlp_search(&format!("ytsearch1:{} - {}", track.artist, track.title))
}

fn run_yt_dlp_search(query: &str) -> Option<VideoMatch> {
    let output = Command::new("yt-dlp")
        .arg(query)
        .arg("--flat-playlist")
        .arg("--print")
        .arg(r#"{"id": "%(id)s", "title": "%(title)s", "url": "%(url)s"}"#)
        .arg("--no-warnings")
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let raw_json = stdout.trim();
    if raw_json.is_empty() {
        return None;
    }

    let val: Value = serde_json::from_str(raw_json)
        .or_else(|_| serde_json::from_str(&fix_json_quotes(raw_json)))
        .ok()?;

    Some(VideoMatch {
        id: val["id"].as_str()?.to_string(),
        title: val["title"].as_str()?.to_string(),
        url: val["url"].as_str()?.to_string(),
    })
}

fn fix_json_quotes(input: &str) -> String {
    if let (Some(start), Some(end)) = (input.find(r#""title": ""#), input.find(r#"", "url""#)) {
        let prefix = &input[..start + 10];
        let middle = &input[start + 10..end];
        let suffix = &input[end..];
        let fixed_middle = middle.replace('"', "\\\"");
        return format!("{}{}{}", prefix, fixed_middle, suffix);
    }
    input.to_string()
}
