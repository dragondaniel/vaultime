// SPDX-FileCopyrightText: 2026 Vaultime contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Online covers, fetched only when the player presses the button in the
//! settings. A game with no image gets one from the web: Steam's image servers
//! for a Steam game, then SteamGridDB by title for everything else. Games that
//! already have an image are left alone. Only the game's title (or Steam app
//! id) leaves the PC. SteamGridDB needs the player's free API key, which sits
//! in the system's credential store.

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use log::{info, warn};
use reqwest::Url;
use reqwest::blocking::Client;
use reqwest::header::CONTENT_TYPE;
use reqwest::redirect::Policy;
use serde_json::Value;

use super::{AssetManager, add_cover};
use crate::constants::STEAM_SOURCE;
use crate::db::connection::Database;
use crate::db::models::Game;
use crate::db::repo::{game_assets, games};
use crate::discovery::steam;
use crate::error::{Result, VaultimeError};
use crate::secure_storage;

/// The `source` of an asset that came from the web.
pub(crate) const ONLINE_SOURCE: &str = "online_cover";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// The largest covers are about 5 MB, far under what artwork may be on disk.
const MAX_DOWNLOAD_BYTES: u64 = 8 * 1024 * 1024;
/// Far above a cover, far under what the rest of the app decodes (16384).
const MAX_DOWNLOAD_SIDE_PX: u32 = 4096;
const MAX_REDIRECTS: usize = 3;
/// Games searched in one run, so a run stays small. The rest wait for the next.
const MAX_SEARCHES_PER_RUN: u32 = 40;
const STEAM_CDN: &str = "https://cdn.cloudflare.steamstatic.com/steam/apps";
const SGDB_API: &str = "https://www.steamgriddb.com/api/v2";
const TEMP_FOLDER: &str = "online-tmp";
/// Games SteamGridDB had no cover for, one `id<TAB>title` per line.
const MISSED_FILE: &str = "online-covers-missed.txt";

fn asset_error(context: &str, error: impl std::fmt::Display) -> VaultimeError {
    VaultimeError::Asset(format!("online cover: {context}: {error}"))
}

/// What looking a game up found.
enum Outcome {
    /// A cover was added.
    Added,
    /// Steam and SteamGridDB were asked and have none.
    NotFound,
    /// Not asked: without a key only Steam games can be looked up.
    NeedsKey,
}

/// Gives shown games that have no image a cover from the web. Returns how many
/// got one, how many were searched without a match, and how many still wait
/// for the next run. A game with an image is never searched. A game without a
/// match is remembered and skipped on later runs, so a run stays small, until
/// `retry_missed` asks again. At most `MAX_SEARCHES_PER_RUN` games are
/// searched. A game that fails is skipped, so one bad answer from the web never
/// stops the rest.
pub fn fetch_missing_covers(
    db: &Database,
    asset_manager: &AssetManager,
    retry_missed: bool,
) -> Result<(u32, u32, u32)> {
    let key = secure_storage::load_steamgriddb_key().ok().flatten();
    let client = Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .user_agent("Vaultime-online-covers")
        // A redirect may only lead to the same few hosts, over https.
        .redirect(Policy::custom(|attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS || !is_allowed_host(attempt.url()) {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }))
        .build()
        .map_err(|error| asset_error("client", error))?;

    let missed_file = asset_manager.cache_dir().join(MISSED_FILE);
    let mut missed = if retry_missed {
        HashSet::new()
    } else {
        load_missed(&missed_file)
    };

    let mut added = 0;
    let mut not_found = 0;
    let mut searched = 0;
    let mut waiting = 0;
    for game in games::list_shown_games(db)? {
        if !game_assets::list_assets_for_game(db, &game.id)?.is_empty() {
            continue;
        }
        let entry = missed_entry(&game);
        if missed.contains(&entry) {
            not_found += 1;
            continue;
        }
        if searched >= MAX_SEARCHES_PER_RUN {
            waiting += 1;
            continue;
        }
        match fetch_missing_cover(db, asset_manager, &client, &game, key.as_deref()) {
            Ok(Outcome::Added) => {
                added += 1;
                searched += 1;
            }
            Ok(Outcome::NotFound) => {
                missed.insert(entry);
                not_found += 1;
                searched += 1;
            }
            // Nothing was asked of the web, so it does not count.
            Ok(Outcome::NeedsKey) => {}
            Err(error) => {
                warn!("online cover for {} failed: {error}", game.title);
                searched += 1;
            }
        }
    }
    save_missed(&missed_file, &missed);
    Ok((added, not_found, waiting))
}

fn fetch_missing_cover(
    db: &Database,
    asset_manager: &AssetManager,
    client: &Client,
    game: &Game,
    key: Option<&str>,
) -> Result<Outcome> {
    let bytes = match steam_cover(client, game) {
        Some(bytes) => bytes,
        None => match key {
            None => return Ok(Outcome::NeedsKey),
            Some(key) => match sgdb_cover(client, &game.title, key)? {
                Some(bytes) => bytes,
                None => return Ok(Outcome::NotFound),
            },
        },
    };

    // The cover pipeline reads files, so the download goes through a short-lived
    // file in the cache folder.
    let folder = asset_manager.cache_dir().join(TEMP_FOLDER);
    fs::create_dir_all(&folder).map_err(|error| asset_error("temp folder", error))?;
    let file = folder.join(format!("{}.{}", uuid::Uuid::new_v4(), extension_of(&bytes)));
    fs::write(&file, &bytes).map_err(|error| asset_error("temp file", error))?;
    let result = add_cover(
        db,
        asset_manager,
        &game.id,
        &file.to_string_lossy(),
        None,
        ONLINE_SOURCE,
    );
    let _ = fs::remove_file(&file);
    result?;

    info!("added an online cover for {}", game.title);
    Ok(Outcome::Added)
}

/// A game with its title, so a renamed game is searched again.
fn missed_entry(game: &Game) -> String {
    format!("{}\t{}", game.id, game.title.replace(['\t', '\n', '\r'], " "))
}

fn load_missed(file: &Path) -> HashSet<String> {
    fs::read_to_string(file)
        .map(|text| text.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

/// Losing this file only means the games are searched once more.
fn save_missed(file: &Path, missed: &HashSet<String>) {
    let mut lines: Vec<&str> = missed.iter().map(String::as_str).collect();
    lines.sort_unstable();
    if let Some(folder) = file.parent() {
        let _ = fs::create_dir_all(folder);
    }
    let _ = fs::write(file, lines.join("\n"));
}

/// Steam keeps a portrait cover for every game on its image servers.
fn steam_cover(client: &Client, game: &Game) -> Option<Vec<u8>> {
    if game.launcher_source.as_deref() != Some(STEAM_SOURCE) {
        return None;
    }
    let app_id = steam::app_id_for_install_folder(Path::new(game.install_folder.as_deref()?))?;
    if app_id.is_empty() || !app_id.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    ["library_600x900_2x.jpg", "library_600x900.jpg"]
        .iter()
        .find_map(|file| download(client, &format!("{STEAM_CDN}/{app_id}/{file}")))
}

/// Looks the title up on SteamGridDB and takes the first portrait grid.
fn sgdb_cover(client: &Client, title: &str, key: &str) -> Result<Option<Vec<u8>>> {

    let mut search = Url::parse(&format!("{SGDB_API}/search/autocomplete/"))
        .map_err(|error| asset_error("search url", error))?;
    search
        .path_segments_mut()
        .map_err(|()| asset_error("search url", "cannot be a base"))?
        .pop_if_empty()
        .push(title);
    let found = get_json(client, search.as_str(), key)?;
    let Some(id) = found["data"][0]["id"].as_u64() else {
        return Ok(None);
    };

    // Portrait first, then whatever the game has.
    for query in [
        "dimensions=600x900&mimes=image/png,image/jpeg&types=static&nsfw=false",
        "mimes=image/png,image/jpeg&types=static&nsfw=false",
    ] {
        let grids = get_json(client, &format!("{SGDB_API}/grids/game/{id}?{query}"), key)?;
        let Some(image) = grids["data"][0]["url"].as_str() else {
            continue;
        };
        if !is_allowed_url(image) {
            continue;
        }
        if let Some(bytes) = download(client, image) {
            return Ok(Some(bytes));
        }
    }
    Ok(None)
}

fn get_json(client: &Client, url: &str, key: &str) -> Result<Value> {
    client
        .get(url)
        .bearer_auth(key)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .and_then(reqwest::blocking::Response::json::<Value>)
        .map_err(|error| asset_error("steamgriddb request", error))
}

/// Only these hosts over https: SteamGridDB and its image servers, and
/// Steam's image servers.
fn is_allowed_host(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str().is_some_and(|host| {
            ["steamgriddb.com", "steamstatic.com"]
                .iter()
                .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
        })
}

fn is_allowed_url(url: &str) -> bool {
    Url::parse(url).ok().is_some_and(|url| is_allowed_host(&url))
}

/// Downloads one image, or nothing unless every check passes: a plain success
/// answer, a content type that is no page or data, a size under the limit that
/// is also kept while reading, the first bytes of a PNG or JPEG, and a picture
/// no larger than a cover.
fn download(client: &Client, url: &str) -> Option<Vec<u8>> {
    let response = client.get(url).send().ok()?;
    if !response.status().is_success() {
        return None;
    }
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_ascii_lowercase());
    if !is_image_type(content_type.as_deref()) {
        return None;
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_DOWNLOAD_BYTES)
    {
        return None;
    }
    // Reading stops past the limit, so a server that sends more than it said
    // cannot fill the memory.
    let mut bytes = Vec::new();
    response
        .take(MAX_DOWNLOAD_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if u64::try_from(bytes.len()).ok()? > MAX_DOWNLOAD_BYTES {
        return None;
    }
    // The bytes decide, not the name or the header.
    (is_png_or_jpeg(&bytes) && has_cover_size(&bytes)).then_some(bytes)
}

/// An image, or a plain binary download, which image servers sometimes send.
/// A page, script, JSON or any other type is refused.
fn is_image_type(content_type: Option<&str>) -> bool {
    match content_type {
        None => true,
        Some(value) => {
            let value = value.split(';').next().unwrap_or_default().trim();
            value.starts_with("image/") || value == "application/octet-stream"
        }
    }
}

fn is_png_or_jpeg(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
        || bytes.starts_with(&[0xFF, 0xD8, 0xFF])
}

/// Reads the size from the image header, without decoding the picture, so a
/// small file that unpacks into a huge image is refused before it is drawn.
fn has_cover_size(bytes: &[u8]) -> bool {
    image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()
        .and_then(|reader| reader.into_dimensions().ok())
        .is_some_and(|(width, height)| {
            (1..=MAX_DOWNLOAD_SIDE_PX).contains(&width)
                && (1..=MAX_DOWNLOAD_SIDE_PX).contains(&height)
        })
}

fn extension_of(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "png"
    } else {
        "jpg"
    }
}
