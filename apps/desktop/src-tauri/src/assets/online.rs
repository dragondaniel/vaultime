// SPDX-FileCopyrightText: 2026 Vaultime contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Online covers, found only when the player presses the button in the
//! settings, and saved only for the covers the player accepts. A game with no
//! image gets its cover from Steam's image servers if it is a Steam game, and
//! otherwise from `SteamGridDB` by title. The player sees what was matched and how the cover
//! will look before anything is saved. Games that already have an image are
//! left alone. Only the game's title (or Steam app id) leaves the PC.
//! `SteamGridDB` needs the player's free API key, which sits in the system's
//! credential store.

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use base64::Engine;
use image::DynamicImage;
use image::codecs::jpeg::JpegEncoder;
use log::{info, warn};
use reqwest::Url;
use reqwest::blocking::Client;
use reqwest::header::CONTENT_TYPE;
use reqwest::redirect::Policy;
use serde::Serialize;
use serde_json::Value;

use super::crop::{decode_artwork, fill_crop, render_cover};
use super::{AssetManager, add_cover};
use crate::constants::{CACHED_JPEG_QUALITY, STEAM_SOURCE};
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
/// Games searched in one run, so a run and the list to check stay short. The
/// rest wait for the next.
const MAX_SEARCHES_PER_RUN: u32 = 10;
/// Covers offered for one game.
const MAX_OPTIONS: usize = 5;
/// How many of the games `SteamGridDB` finds for a title give covers.
const SGDB_MATCHES: usize = 2;
const STEAM_CDN: &str = "https://cdn.cloudflare.steamstatic.com/steam/apps";
const SGDB_API: &str = "https://www.steamgriddb.com/api/v2";
const TEMP_FOLDER: &str = "online-tmp";
/// Games `SteamGridDB` had no cover for, one `id<TAB>title` per line.
const MISSED_FILE: &str = "online-covers-missed.txt";

fn asset_error(context: &str, error: impl std::fmt::Display) -> VaultimeError {
    VaultimeError::Asset(format!("online cover: {context}: {error}"))
}

/// One cover the player can pick for a game.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverOption {
    /// What the match is called where it was found, to check it is the right game.
    pub matched_name: String,
    /// `Steam` or `SteamGridDB`.
    pub source: String,
    /// The full image, which `apply_online_cover` downloads again.
    pub image_url: String,
    /// How the cover will look, as a data URL.
    pub preview: String,
}

/// The covers found for a game, for the player to pick one or skip.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverProposal {
    pub game_id: String,
    pub game_title: String,
    pub options: Vec<CoverOption>,
}

/// The result of a search: the covers to check, how many games had no match
/// and are skipped from now on, and how many wait for the next search.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverSearch {
    pub proposals: Vec<CoverProposal>,
    pub not_found: u32,
    pub waiting: u32,
}

/// A cover that was found and downloaded.
struct Found {
    matched_name: String,
    source: &'static str,
    image_url: String,
    bytes: Vec<u8>,
}

/// What looking a game up found.
enum Lookup {
    Found(Vec<Found>),
    /// Steam and `SteamGridDB` were asked and have none.
    NotFound,
    /// Not asked: without a key only Steam games can be looked up.
    NeedsKey,
}

/// Looks up covers for shown games that have no image, and returns them for
/// the player to check. Nothing is saved. A game with an image is never
/// searched. A game without a match is remembered and skipped on later
/// searches until `retry_missed` asks again. At most `MAX_SEARCHES_PER_RUN`
/// games are searched. A game that fails is skipped, so one bad answer from
/// the web never stops the rest.
pub fn find_online_covers(
    db: &Database,
    asset_manager: &AssetManager,
    retry_missed: bool,
) -> Result<CoverSearch> {
    let key = secure_storage::load_steamgriddb_key().ok().flatten();
    let client = build_client()?;

    let missed_file = asset_manager.cache_dir().join(MISSED_FILE);
    let mut missed = if retry_missed {
        HashSet::new()
    } else {
        load_missed(&missed_file)
    };

    let mut proposals = Vec::new();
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
        match find_covers(&client, &game, key.as_deref()) {
            Ok(Lookup::Found(found)) => {
                searched += 1;
                let options = options_of(found);
                if !options.is_empty() {
                    proposals.push(CoverProposal {
                        game_id: game.id,
                        game_title: game.title,
                        options,
                    });
                }
            }
            Ok(Lookup::NotFound) => {
                missed.insert(entry);
                not_found += 1;
                searched += 1;
            }
            // Nothing was asked of the web, so it does not count.
            Ok(Lookup::NeedsKey) => {}
            Err(error) => {
                warn!("online cover for {} failed: {error}", game.title);
                searched += 1;
            }
        }
    }
    save_missed(&missed_file, &missed);
    Ok(CoverSearch {
        proposals,
        not_found,
        waiting,
    })
}

/// Saves a cover the player accepted. The image is downloaded again and
/// checked again, and only from the hosts this module talks to. Returns false
/// if the game has an image by now.
pub fn apply_online_cover(
    db: &Database,
    asset_manager: &AssetManager,
    game_id: &str,
    image_url: &str,
) -> Result<bool> {
    if !is_allowed_url(image_url) {
        return Err(asset_error("address", "not an allowed image address"));
    }
    if !game_assets::list_assets_for_game(db, game_id)?.is_empty() {
        return Ok(false);
    }
    let client = build_client()?;
    let Some(bytes) = download(&client, image_url) else {
        return Err(asset_error(
            "download",
            "the image was refused or not found",
        ));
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
        game_id,
        &file.to_string_lossy(),
        None,
        ONLINE_SOURCE,
    );
    let _ = fs::remove_file(&file);
    result?;

    info!("saved an online cover for game {game_id}");
    Ok(true)
}

/// Remembers a game whose proposed cover the player refused, so it is not
/// offered again until they retry.
pub fn skip_online_cover(db: &Database, asset_manager: &AssetManager, game_id: &str) -> Result<()> {
    let game = games::get_game(db, game_id)?;
    let file = asset_manager.cache_dir().join(MISSED_FILE);
    let mut missed = load_missed(&file);
    missed.insert(missed_entry(&game));
    save_missed(&file, &missed);
    Ok(())
}

fn build_client() -> Result<Client> {
    Client::builder()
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
        .map_err(|error| asset_error("client", error))
}

/// The covers for a game. A Steam game gets its own Steam cover and nothing
/// else. `SteamGridDB` is only asked for a game that has no Steam cover, up to
/// `MAX_OPTIONS` covers, and only when the player saved a key.
fn find_covers(client: &Client, game: &Game, key: Option<&str>) -> Result<Lookup> {
    if let Some(found) = steam_cover(client, game) {
        return Ok(Lookup::Found(vec![found]));
    }
    let Some(key) = key else {
        return Ok(Lookup::NeedsKey);
    };
    let found = sgdb_covers(client, &game.title, key, MAX_OPTIONS)?;
    Ok(if found.is_empty() {
        Lookup::NotFound
    } else {
        Lookup::Found(found)
    })
}

/// The covers that found a preview, as the player is offered them.
fn options_of(found: Vec<Found>) -> Vec<CoverOption> {
    found
        .into_iter()
        .filter_map(|cover| match preview_of(&cover.bytes) {
            Ok(preview) => Some(CoverOption {
                matched_name: cover.matched_name,
                source: cover.source.to_owned(),
                image_url: cover.image_url,
                preview,
            }),
            Err(error) => {
                warn!("preview of a cover failed: {error}");
                None
            }
        })
        .collect()
}

/// How the cover will look once saved, as a data URL for the page.
fn preview_of(bytes: &[u8]) -> Result<String> {
    let image = decode_artwork(bytes, Path::new("cover.jpg"))?;
    let crop = fill_crop(image.width(), image.height());
    let cover = DynamicImage::ImageRgba8(render_cover(&image, crop)?);
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, CACHED_JPEG_QUALITY)
        .encode_image(&cover.to_rgb8())
        .map_err(|error| asset_error("preview", error))?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(jpeg);
    Ok(format!("data:image/jpeg;base64,{encoded}"))
}

/// A game with its title, so a renamed game is searched again.
fn missed_entry(game: &Game) -> String {
    format!(
        "{}\t{}",
        game.id,
        game.title.replace(['\t', '\n', '\r'], " ")
    )
}

fn load_missed(file: &Path) -> HashSet<String> {
    let Ok(text) = fs::read_to_string(file) else {
        return HashSet::new();
    };
    text.lines().map(str::to_owned).collect()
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

/// Steam keeps a portrait cover for every game on its image servers. The app
/// id comes from the game's folder, so the match is exact.
fn steam_cover(client: &Client, game: &Game) -> Option<Found> {
    if game.launcher_source.as_deref() != Some(STEAM_SOURCE) {
        return None;
    }
    let app_id = steam::app_id_for_install_folder(Path::new(game.install_folder.as_deref()?))?;
    if app_id.is_empty() || !app_id.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    ["library_600x900_2x.jpg", "library_600x900.jpg"]
        .iter()
        .find_map(|file| {
            let image_url = format!("{STEAM_CDN}/{app_id}/{file}");
            let bytes = download(client, &image_url)?;
            Some(Found {
                matched_name: game.title.clone(),
                source: "Steam",
                image_url,
                bytes,
            })
        })
}

/// Looks the title up on `SteamGridDB` and takes portrait grids of the first
/// matches, the first match first, up to `wanted` of them in all.
fn sgdb_covers(client: &Client, title: &str, key: &str, wanted: usize) -> Result<Vec<Found>> {
    let mut search = Url::parse(&format!("{SGDB_API}/search/autocomplete/"))
        .map_err(|error| asset_error("search url", error))?;
    search
        .path_segments_mut()
        .map_err(|()| asset_error("search url", "cannot be a base"))?
        .pop_if_empty()
        .push(title);
    let results = get_json(client, search.as_str(), key)?;

    let mut covers: Vec<Found> = Vec::new();
    for game in items(&results["data"]).iter().take(SGDB_MATCHES) {
        let Some(id) = game["id"].as_u64() else {
            continue;
        };
        let name = game["name"].as_str().unwrap_or(title);
        let grids = get_json(
            client,
            &format!(
                "{SGDB_API}/grids/game/{id}?dimensions=600x900,342x482,660x930\
                 &mimes=image/png,image/jpeg&types=static&nsfw=false"
            ),
            key,
        )?;
        for grid in items(&grids["data"]) {
            if covers.len() >= wanted {
                return Ok(covers);
            }
            let Some(image_url) = grid["url"].as_str() else {
                continue;
            };
            if !is_allowed_url(image_url) || covers.iter().any(|cover| cover.image_url == image_url)
            {
                continue;
            }
            if let Some(bytes) = download(client, image_url) {
                covers.push(Found {
                    matched_name: name.to_owned(),
                    source: "SteamGridDB",
                    image_url: image_url.to_owned(),
                    bytes,
                });
            }
        }
    }
    Ok(covers)
}

/// The items of a JSON list, or none where it is no list.
fn items(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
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

/// Only these hosts over https: `SteamGridDB` and its image servers, and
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
    Url::parse(url).is_ok_and(|url| is_allowed_host(&url))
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
        .map(str::to_ascii_lowercase);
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
    content_type.is_none_or(|value| {
        let value = value.split(';').next().unwrap_or_default().trim();
        value.starts_with("image/") || value == "application/octet-stream"
    })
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

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{ImageFormat, RgbImage};

    use super::*;

    fn png_of(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        RgbImage::new(width, height)
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        bytes
    }

    #[test]
    fn only_https_addresses_of_the_two_sites_are_allowed() {
        assert!(is_allowed_url("https://cdn2.steamgriddb.com/grid/a.png"));
        assert!(is_allowed_url("https://www.steamgriddb.com/api/v2/search"));
        assert!(is_allowed_url(
            "https://cdn.cloudflare.steamstatic.com/steam/apps/1/library_600x900.jpg"
        ));
        assert!(!is_allowed_url("http://cdn2.steamgriddb.com/grid/a.png"));
        assert!(!is_allowed_url(
            "https://steamgriddb.com.evil.example/a.png"
        ));
        assert!(!is_allowed_url("https://evilsteamgriddb.com/a.png"));
        assert!(!is_allowed_url("https://example.com/a.png"));
        assert!(!is_allowed_url("file:///etc/passwd"));
        assert!(!is_allowed_url("not an address"));
    }

    #[test]
    fn pages_and_data_are_not_images() {
        assert!(is_image_type(None));
        assert!(is_image_type(Some("image/png")));
        assert!(is_image_type(Some("image/jpeg; charset=binary")));
        assert!(is_image_type(Some("application/octet-stream")));
        assert!(!is_image_type(Some("text/html")));
        assert!(!is_image_type(Some("application/json")));
        assert!(!is_image_type(Some("application/javascript")));
    }

    #[test]
    fn only_the_first_bytes_of_a_png_or_jpeg_pass() {
        assert!(is_png_or_jpeg(&png_of(2, 2)));
        assert!(is_png_or_jpeg(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00]));
        assert!(!is_png_or_jpeg(b"GIF89a"));
        assert!(!is_png_or_jpeg(b"<html><body>hello</body></html>"));
        assert!(!is_png_or_jpeg(b"MZ\x90\x00"));
        assert!(!is_png_or_jpeg(&[]));
    }

    #[test]
    fn a_picture_larger_than_a_cover_is_refused_from_its_header() {
        assert!(has_cover_size(&png_of(600, 900)));
        assert!(has_cover_size(&png_of(MAX_DOWNLOAD_SIDE_PX, 1)));
        assert!(!has_cover_size(&png_of(MAX_DOWNLOAD_SIDE_PX + 1, 1)));
        assert!(!has_cover_size(b"not an image at all"));
    }

    #[test]
    fn the_extension_follows_the_bytes() {
        assert_eq!(extension_of(&png_of(2, 2)), "png");
        assert_eq!(extension_of(&[0xFF, 0xD8, 0xFF]), "jpg");
    }

    #[test]
    fn games_without_a_match_are_remembered_in_a_file() {
        let folder = std::env::temp_dir().join(format!("vaultime-online-{}", uuid::Uuid::new_v4()));
        let file = folder.join(MISSED_FILE);
        assert!(load_missed(&file).is_empty());

        let missed: HashSet<String> = ["a\tOne".to_owned(), "b\tTwo".to_owned()].into();
        save_missed(&file, &missed);
        assert_eq!(load_missed(&file), missed);

        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_preview_is_a_jpeg_data_url() {
        let preview = preview_of(&png_of(300, 450)).unwrap();
        assert!(preview.starts_with("data:image/jpeg;base64,"));
    }
}
