// SPDX-FileCopyrightText: 2026 Dominik Schwimmbeck
// SPDX-License-Identifier: GPL-3.0-or-later

//! Folder scanner that finds game executables in common install locations.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use log::info;
use walkdir::WalkDir;

use crate::constants::{DISCOVERY_SCAN_DEPTH, SCAN_FOLDERS_MAX, SCAN_FOLDERS_SETTING};
use crate::db::connection::Database;
use crate::db::repo::settings;
use crate::error::Result;
use crate::paths::path_key;

use super::{DiscoveredGame, is_executable, library_executables, metadata};

/// Scans the given folders for game executables.
///
/// Games already in the library come back with `already_added` set so the UI
/// can tell new finds from duplicates.
pub fn scan_folders(db: &Database, paths: &[String]) -> Result<Vec<DiscoveredGame>> {
    let existing = library_executables(db)?;
    let mut seen = HashSet::new();
    let mut results = Vec::new();

    for root in paths.iter().map(Path::new).filter(|root| root.is_dir()) {
        info!("scanning folder for games: {}", root.display());

        let entries = WalkDir::new(root)
            .max_depth(DISCOVERY_SCAN_DEPTH)
            .follow_links(false)
            .into_iter()
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_type().is_file() && is_executable(entry.path()))
            .filter(|entry| {
                metadata::is_likely_game_executable(&entry.file_name().to_string_lossy())
            });

        for entry in entries {
            let exe_path = entry.path().to_string_lossy().into_owned();
            if !seen.insert(path_key(&exe_path)) {
                continue;
            }

            results.push(DiscoveredGame::new(
                &existing,
                metadata::infer_title(&exe_path),
                entry.path(),
                entry
                    .path()
                    .parent()
                    .map(|parent| parent.to_string_lossy().into_owned()),
                "folder_scan",
                None,
            ));
        }
    }

    info!("folder scan found {} candidate(s)", results.len());
    Ok(results)
}

/// The game folders the player saved, or none while they never changed them.
/// An empty list is a choice too: nothing is scanned.
pub fn chosen_folders(db: &Database) -> Result<Option<Vec<String>>> {
    let Some(saved) = settings::get_setting(db, SCAN_FOLDERS_SETTING)? else {
        return Ok(None);
    };
    Ok(serde_json::from_str(&saved).ok())
}

/// Saves the game folders the player chose, which take the place of the
/// default ones. Blank entries, relative paths and repeats are dropped, and at
/// most `SCAN_FOLDERS_MAX` are kept. Returns the list that was saved.
pub fn save_chosen_folders(db: &Database, folders: &[String]) -> Result<Vec<String>> {
    let mut keys = HashSet::new();
    let kept: Vec<String> = folders
        .iter()
        .map(|folder| folder.trim().to_owned())
        .filter(|folder| !folder.is_empty() && Path::new(folder).is_absolute())
        .filter(|folder| keys.insert(path_key(folder)))
        .take(SCAN_FOLDERS_MAX)
        .collect();
    let text = serde_json::to_string(&kept)
        .map_err(|error| crate::error::VaultimeError::Invalid(error.to_string()))?;
    settings::set_setting(db, SCAN_FOLDERS_SETTING, &text)?;
    Ok(kept)
}

/// Brings back the default game folders.
pub fn reset_chosen_folders(db: &Database) -> Result<()> {
    settings::set_setting(db, SCAN_FOLDERS_SETTING, "")
}

/// The folders as the settings show them: the ones the player saved, or else
/// the default ones that exist.
pub fn shown_folders(db: &Database) -> Result<Vec<String>> {
    Ok(chosen_folders(db)?.unwrap_or_else(default_scan_paths))
}

/// The folders to scan: the ones shown, as far as they exist.
pub fn scan_paths(db: &Database) -> Result<Vec<String>> {
    Ok(match chosen_folders(db)? {
        None => default_scan_paths(),
        Some(folders) => existing_folders(folders.into_iter().map(PathBuf::from).collect()),
    })
}

/// Default folders to scan on this platform. Only existing folders are returned.
///
/// Steam libraries are left out because Steam discovery covers them. Tests
/// never look at the drives of the PC they run on.
pub fn default_scan_paths() -> Vec<String> {
    if cfg!(test) {
        return Vec::new();
    }
    existing_folders(candidate_paths())
}

/// The folders among `paths` that exist.
fn existing_folders(paths: Vec<PathBuf>) -> Vec<String> {
    paths
        .into_iter()
        .filter(|path| path.is_dir())
        .map(|path| path.to_string_lossy().into_owned())
        .collect()
}

#[cfg(windows)]
fn candidate_paths() -> Vec<PathBuf> {
    // Default library folders of the common launchers, relative to a drive root.
    const LIBRARY_FOLDERS: &[&str] = &[
        "Games",
        "Epic Games",
        "GOG Games",
        "XboxGames",
        r"Program Files\Epic Games",
        r"Program Files (x86)\GOG Galaxy\Games",
        r"Program Files\EA Games",
        r"Program Files (x86)\Ubisoft\Ubisoft Game Launcher\games",
        r"Program Files (x86)\Battle.net\Games",
    ];

    fixed_drives()
        .into_iter()
        .flat_map(|drive| LIBRARY_FOLDERS.iter().map(move |folder| drive.join(folder)))
        .collect()
}

/// Roots of the local fixed drives, skipping removable and network drives.
#[cfg(windows)]
pub(crate) fn fixed_drives() -> Vec<PathBuf> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;

    // SAFETY: GetLogicalDrives has no preconditions.
    let mask = unsafe { GetLogicalDrives() };

    (0..26_u8)
        .filter(|index| mask & (1 << index) != 0)
        .map(|index| char::from(b'A' + index))
        .filter(|letter| {
            let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain([0]).collect();
            // SAFETY: `root` is a null-terminated UTF-16 string that outlives the call.
            unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_FIXED }
        })
        .map(|letter| PathBuf::from(format!("{letter}:\\")))
        .collect()
}

#[cfg(target_os = "linux")]
fn candidate_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(home) = dirs::home_dir() {
        // Heroic and Lutris both default to ~/Games.
        paths.push(home.join("Games"));
        paths.push(home.join("games"));
    }
    paths.push(PathBuf::from("/opt/games"));
    paths.push(PathBuf::from("/usr/games"));
    paths
}

#[cfg(target_os = "macos")]
fn candidate_paths() -> Vec<PathBuf> {
    let mut paths = vec![PathBuf::from("/Applications")];
    if let Some(home) = dirs::home_dir() {
        paths.push(home.join("Applications"));
    }
    paths
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn candidate_paths() -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_the_folders_that_exist() {
        let here = std::env::temp_dir();
        let gone = here.join(format!("vaultime-gone-{}", uuid::Uuid::new_v4()));
        assert_eq!(
            existing_folders(vec![here.clone(), gone]),
            [here.to_string_lossy().into_owned()]
        );
    }

    #[test]
    fn nothing_is_saved_until_the_player_changes_the_folders() {
        let db = Database::open_in_memory().unwrap();
        assert_eq!(chosen_folders(&db).unwrap(), None);
        assert_eq!(scan_paths(&db).unwrap(), default_scan_paths());
        assert_eq!(shown_folders(&db).unwrap(), default_scan_paths());
    }

    #[test]
    fn chosen_folders_are_cleaned_before_they_are_saved() {
        let db = Database::open_in_memory().unwrap();
        let here = std::env::temp_dir().to_string_lossy().into_owned();
        let kept = save_chosen_folders(
            &db,
            &[
                format!("  {here}  "),
                here.clone(),
                String::new(),
                "relative/folder".to_owned(),
            ],
        )
        .unwrap();
        assert_eq!(kept, [here]);
        assert_eq!(chosen_folders(&db).unwrap(), Some(kept));
    }

    #[test]
    fn chosen_folders_take_the_place_of_the_defaults() {
        let db = Database::open_in_memory().unwrap();
        let here = std::env::temp_dir().to_string_lossy().into_owned();
        let gone = std::env::temp_dir()
            .join(format!("vaultime-gone-{}", uuid::Uuid::new_v4()))
            .to_string_lossy()
            .into_owned();
        save_chosen_folders(&db, &[here.clone(), gone.clone()]).unwrap();
        // The settings show both, and only the one that exists is scanned.
        assert_eq!(shown_folders(&db).unwrap(), [here.clone(), gone]);
        assert_eq!(scan_paths(&db).unwrap(), [here]);

        // Removing every folder is a choice: nothing is scanned.
        save_chosen_folders(&db, &[]).unwrap();
        assert!(scan_paths(&db).unwrap().is_empty());

        reset_chosen_folders(&db).unwrap();
        assert_eq!(chosen_folders(&db).unwrap(), None);
        assert_eq!(scan_paths(&db).unwrap(), default_scan_paths());
    }

    #[test]
    fn no_more_than_the_most_folders_are_kept() {
        let db = Database::open_in_memory().unwrap();
        let base = std::env::temp_dir();
        let many: Vec<String> = (0..SCAN_FOLDERS_MAX + 10)
            .map(|index| {
                base.join(format!("games-{index}"))
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(
            save_chosen_folders(&db, &many).unwrap().len(),
            SCAN_FOLDERS_MAX
        );
    }

    #[cfg(windows)]
    #[test]
    fn system_drive_is_fixed() {
        assert!(
            fixed_drives()
                .iter()
                .any(|drive| drive.join("Windows").is_dir())
        );
    }
}
