use log::{debug, error};
use rayon::iter::{IntoParallelIterator, ParallelIterator};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::{csv_parser::read_csv, song::Song};

#[derive(Debug, serde::Deserialize, serde::Serialize, Clone)]
pub struct Record {
    #[serde(rename = "File")]
    pub file: String,
    #[serde(rename = "Game")]
    pub game: String,
}

impl Record {
    pub fn get_sets(filename: &str) -> Result<Vec<Self>, Box<dyn std::error::Error>> {
        let records: Vec<Record> = match read_csv(&filename) {
            Ok(data) => data,
            Err(e) => {
                error!("Error while reading File '{}': {}", filename, e);
                return Err(e.into());
            }
        };
        Ok(records)
    }
}

#[derive(Debug, Clone)]
pub struct ParsedRecord {
    pub file: String,
    //pub game: String,
    pub songs: Vec<Song>,
}
impl ParsedRecord {
    pub fn from_record(record: Record, folder: &str) -> Self {
        let path = format!("{}/{}", folder.trim_end_matches('/'), record.file);
        debug!("reading {}", path);
        let songs: Vec<Song> = read_csv(&path).unwrap_or_else(|e| {
            error!("Error while parsing songs from {}: {}", record.file, e);
            Vec::new()
        });
        Self {
            file: record.file,
            //game: record.game,
            songs,
        }
    }
    pub fn write_songs_csv(&self, folder: &str) -> Result<(), Box<dyn std::error::Error>> {
        let path = format!("{}/{}", folder.trim_end_matches('/'), self.file);
        let mut wtr = csv::Writer::from_path(path)?;

        for song in &self.songs {
            wtr.serialize(song)?;
        }

        wtr.flush()?;
        Ok(())
    }
    pub fn validate_urls(&self) -> bool {
        let error_count = AtomicUsize::new(0);
        <Vec<Song> as Clone>::clone(&self.songs)
            .into_par_iter()
            .for_each(|record| {
                let id = record.get_yt_id();
                if let None = id {
                    error!(
                        "File: {}, Song: {}, Artist: {} failed to parse URL: {}",
                        self.file, record.title, record.artist, record.url
                    );
                    error_count.fetch_add(1, Ordering::SeqCst);
                }
            });
        error_count.load(Ordering::SeqCst) == 0
    }
}
