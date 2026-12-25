mod checker;
use crate::checker::Checker;
use crate::checker::check_set;
use crate::record::ParsedRecord;
use crate::record::Record;
use log::warn;
use rayon::iter::IntoParallelIterator;
use rayon::iter::ParallelIterator;
mod csv_parser;
mod record;
mod song;
mod spotify;
use clap::Parser;
use log::{error, info};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct Args {
    /// Path to the CSV file containing the playlists
    #[arg(short, long, default_value = "playlists.csv")]
    playlists: String,
    /// Output folder for the updated playlists
    #[arg(short, long, default_value = "playlists/")]
    output_folder: String,
    /// Input folder containing the original playlists
    #[arg(short, long, default_value = "playlists/")]
    input_folder: String,
    /// List of files to check
    #[arg(short, long)]
    file: Vec<String>,
    /// Update metadata of songs
    #[arg(short, long)]
    metadata: bool,
    /// Check availability of songs
    #[arg(short, long)]
    availability: bool,
    /// Update Video urls of songs to given location
    #[arg(short, long)]
    update_urls: bool,
    /// Countrycode for checking the urls
    #[arg(short, long, default_value = "DE")]
    country: String,
    /// Validate the hash and videoid of the songs in the playlists
    #[arg(short, long)]
    validate: bool,
    /// Set the logging level (error, warn, info, debug, trace)
    #[arg(short, long, default_value = "info")]
    log_level: String,
    /// Check spotify.json for new sets and add them to playlists.csv
    #[arg(short, long)]
    spotify: bool,
    /// Path to spotify.json
    #[arg(long, default_value = "spotify.json")]
    spotify_json: String,
    /// Only list new sets from spotify.json without fetching or writing files
    #[arg(long)]
    dry_run: bool,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(&args.log_level))
        .init();

    let error_count = AtomicUsize::new(0);

    if args.spotify {
        let spotify = spotify::Spotify::from_json(&args.spotify_json)?;
        if args.dry_run {
            let existing_sets = Record::get_sets(&args.playlists)?;
            let (new_sets, updated_sets) =
                spotify.find_changes(&existing_sets, &args.output_folder);

            if new_sets.is_empty() && updated_sets.is_empty() {
                info!("No new or updated sets found in {}", args.spotify_json);
            }
            if !new_sets.is_empty() {
                println!(
                    "Found {} new set(s) in {}:",
                    new_sets.len(),
                    args.spotify_json
                );
                for gs in new_sets {
                    println!(
                        "  {} -> {} ({} cards)",
                        gs.filename(),
                        gs.display_name(),
                        gs.gameset_data.cards.len()
                    );
                }
            }
            if !updated_sets.is_empty() {
                println!(
                    "Found {} updated set(s) in {}:",
                    updated_sets.len(),
                    args.spotify_json
                );
                for u in updated_sets {
                    println!(
                        "  {} -> {} (csv: {} cards, json: {} cards, +{} missing, -{} extra)",
                        u.gameset.filename(),
                        u.gameset.display_name(),
                        u.existing_cards,
                        u.gameset.gameset_data.cards.len(),
                        u.missing_cards.len(),
                        u.extra_cards.len()
                    );
                }
            }
            return Ok(());
        }
        spotify
            .sync_new_sets(&args.playlists, &args.output_folder)
            .await?;
        return Ok(());
    }

    let all_sets = Record::get_sets(&args.playlists)?;

    let sets: Vec<Record> = if args.file.is_empty() {
        all_sets
    } else {
        all_sets
            .into_iter()
            .filter(|set| args.file.contains(&set.file))
            .collect()
    };

    if args.validate {
        sets.clone().into_par_iter().for_each(|record| {
            if !check_set(&record.file, &args.input_folder) {
                error_count.fetch_add(1, Ordering::SeqCst);
            }
        });
    }
    if args.metadata || args.availability || args.update_urls {
        let checker = Checker::new();
        let mut parsed_sets: Vec<(Record, ParsedRecord)> = Vec::new();

        for set in sets {
            info!("Loading: {}", set.game);
            let parsed = ParsedRecord::from_record(set.clone(), &args.input_folder);
            if parsed.songs.is_empty() {
                warn!("No songs found for {} - skipping", set.game);
                error_count.fetch_add(1, Ordering::SeqCst);
                continue;
            }

            if !parsed.validate_urls() {
                error_count.fetch_add(1, Ordering::SeqCst);
            }

            parsed_sets.push((set, parsed));
        }

        if args.metadata {
            for (_set, parsed) in &mut parsed_sets {
                let n = checker.update_metadata(&mut parsed.songs).await?;
                if n > 0 {
                    info!("Updated metadata for {n} songs in {}", parsed.file);
                    parsed.write_songs_csv(&args.output_folder)?;
                }
            }
        }

        if args.availability || args.update_urls {
            let mut seen_ids: HashSet<String> = HashSet::new();
            let mut unique_ids: Vec<String> = Vec::new();

            for (_set, parsed) in &parsed_sets {
                for song in &parsed.songs {
                    if let Some(id) = song.get_yt_id() {
                        if seen_ids.insert(id.clone()) {
                            unique_ids.push(id);
                        }
                    }
                }
            }

            info!(
                "Checking availability of {} distinct songs across {} sets",
                unique_ids.len(),
                parsed_sets.len()
            );

            let mut unavailable_ids: HashSet<String> = HashSet::new();
            for chunk in unique_ids.chunks(50) {
                let id_refs: Vec<&str> = chunk.iter().map(|s| s.as_str()).collect();
                match checker.check_availability(id_refs, &args.country).await {
                    Ok(results) => {
                        for (id, is_available) in results {
                            if !is_available {
                                unavailable_ids.insert(id);
                            }
                        }
                    }
                    Err(e) => {
                        error!("API availability check failed: {}", e);
                        error_count.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }

            // Cache replacements so a blocked song shared across playlists is only searched once
            let mut replacement_cache: HashMap<String, (String, String)> = HashMap::new();

            for (set, parsed) in &mut parsed_sets {
                let mut modified = false;

                for song in &mut parsed.songs {
                    let Some(id) = song.get_yt_id() else {
                        continue;
                    };

                    if !unavailable_ids.contains(&id) {
                        continue;
                    }

                    info!(
                        "BLOCKED in {} ({}): {} - {} ({})",
                        args.country, set.game, song.artist, song.title, song.url
                    );
                    error_count.fetch_add(1, Ordering::SeqCst);

                    if args.update_urls {
                        if let Some((new_url, new_title)) = replacement_cache.get(&id) {
                            song.url = new_url.clone();
                            song.youtube_title = new_title.clone();
                            song.hashed = song.generate_hash();
                            info!("Reused cached Url: {}", song.url);
                            modified = true;
                        } else if checker.update_song_url(song).await? {
                            replacement_cache
                                .insert(id, (song.url.clone(), song.youtube_title.clone()));
                            info!("New Url: {}", song.url);
                            modified = true;
                        }
                    }
                }

                if modified {
                    parsed.write_songs_csv(&args.output_folder)?;
                }
            }
        }
    }
    let final_errors = error_count.load(Ordering::SeqCst);
    if final_errors > 0 {
        std::process::exit(1);
    }
    Ok(())
}
