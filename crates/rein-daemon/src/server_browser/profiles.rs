//! The switch and the profiles a person made (ADR-283).
//!
//! They live in `server-browser.json` in the data folder. A profile is a name,
//! the person's preferences and an empty folder; what its pages store there
//! afterwards belongs to the browser, and rein never opens those files. A
//! settings file that cannot be read leaves the browser off.

use std::path::{Path, PathBuf};

use chrono::Utc;
use rein_protocol::{
    SERVER_BROWSER_NAME_MAX, SERVER_BROWSER_PROFILES_MAX, ServerBrowserPrefs, ServerBrowserProfile,
};
use serde::{Deserialize, Serialize};

use super::policy;

/// The file in the daemon's data folder.
pub const FILE: &str = "server-browser.json";

/// The folder, in the daemon's data folder, that holds everything the browser
/// writes.
pub const FOLDER: &str = "server-browser";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    profiles: Vec<ServerBrowserProfile>,
}

/// What is saved, and where.
#[derive(Debug)]
pub struct Profiles {
    data_dir: PathBuf,
    saved: Saved,
}

/// Why a profile was not saved.
#[derive(Debug, PartialEq, Eq)]
pub enum ProfileError {
    /// What was sent is not usable, in words.
    Invalid(String),
    /// There is no such profile.
    Missing,
    /// The file or folder could not be written.
    Io(String),
}

impl From<std::io::Error> for ProfileError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// Whether `id` is one this module makes, so it is safe as a folder's name.
fn is_id(id: &str) -> bool {
    id.strip_prefix("bp_")
        .is_some_and(|rest| rest.len() == 32 && rest.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// Makes `path` and its parents, readable by this account only.
pub fn private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn checked_name(name: &str) -> Result<String, ProfileError> {
    let name = name.trim();
    let length = name.chars().count();
    if length == 0 || length > SERVER_BROWSER_NAME_MAX || name.chars().any(char::is_control) {
        return Err(ProfileError::Invalid(format!(
            "a profile's name is 1 to {SERVER_BROWSER_NAME_MAX} characters"
        )));
    }
    if name.eq_ignore_ascii_case("private") {
        return Err(ProfileError::Invalid(
            "\"private\" is what a tab without a profile is called".into(),
        ));
    }
    Ok(name.to_owned())
}

/// Trims the preferences and refuses what the browser could not use.
pub fn checked_prefs(prefs: ServerBrowserPrefs) -> Result<ServerBrowserPrefs, ProfileError> {
    let filled = |text: Option<String>| {
        text.map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
    };
    let language = filled(prefs.language);
    if let Some(language) = &language {
        let mut parts = language.split('-');
        let first = parts.next().unwrap_or_default();
        let plain = (2..=3).contains(&first.len())
            && first.bytes().all(|byte| byte.is_ascii_alphabetic())
            && parts.all(|part| {
                (2..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())
            });
        if !plain || language.len() > 35 {
            return Err(ProfileError::Invalid(
                "the language is a code like en-GB or de".into(),
            ));
        }
    }
    let time_zone = filled(prefs.time_zone);
    if let Some(zone) = &time_zone
        && zone.parse::<chrono_tz::Tz>().is_err()
    {
        return Err(ProfileError::Invalid(
            "the time zone is a name like Europe/Berlin".into(),
        ));
    }
    let home_page = filled(prefs.home_page)
        .map(|page| {
            policy::read(&page)
                .map(String::from)
                .map_err(|refusal| ProfileError::Invalid(refusal.words()))
        })
        .transpose()?;
    Ok(ServerBrowserPrefs {
        language,
        time_zone,
        appearance: prefs.appearance,
        home_page,
    })
}

impl Profiles {
    /// Reads what is saved in `data_dir`.
    pub fn load(data_dir: &Path) -> Self {
        let saved = std::fs::read(data_dir.join(FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Saved>(&bytes).ok())
            .map(|mut saved| {
                saved.profiles.retain(|profile| is_id(&profile.id));
                saved
            })
            .unwrap_or_default();
        Self {
            data_dir: data_dir.to_owned(),
            saved,
        }
    }

    /// Whether the switch is on.
    pub fn enabled(&self) -> bool {
        self.saved.enabled
    }

    /// The profiles, oldest first.
    pub fn list(&self) -> &[ServerBrowserProfile] {
        &self.saved.profiles
    }

    /// One profile.
    pub fn get(&self, id: &str) -> Option<&ServerBrowserProfile> {
        self.saved.profiles.iter().find(|profile| profile.id == id)
    }

    /// Everything the browser writes for profile `id`.
    pub fn folder(&self, id: &str) -> PathBuf {
        self.data_dir.join(FOLDER).join("profiles").join(id)
    }

    /// Where private tabs' browsers keep their files while they run.
    pub fn private_root(&self) -> PathBuf {
        self.data_dir.join(FOLDER).join("private")
    }

    /// Writes `next`, then puts it into effect.
    fn save(&mut self, next: Saved) -> Result<(), ProfileError> {
        std::fs::create_dir_all(&self.data_dir)?;
        let bytes =
            serde_json::to_vec(&next).map_err(|error| ProfileError::Io(error.to_string()))?;
        crate::text_generation::write_atomic(&self.data_dir.join(FILE), &bytes)?;
        self.saved = next;
        Ok(())
    }

    /// Saves the switch.
    pub fn set_enabled(&mut self, enabled: bool) -> Result<(), ProfileError> {
        let mut next = self.saved.clone();
        next.enabled = enabled;
        self.save(next)
    }

    fn name_is_free(&self, name: &str, but: Option<&str>) -> Result<(), ProfileError> {
        let taken = self.saved.profiles.iter().any(|profile| {
            Some(profile.id.as_str()) != but && profile.name.to_lowercase() == name.to_lowercase()
        });
        if taken {
            return Err(ProfileError::Invalid(format!(
                "there is already a profile called {name}"
            )));
        }
        Ok(())
    }

    /// Makes an empty profile that agents may not use.
    pub fn create(
        &mut self,
        name: &str,
        prefs: ServerBrowserPrefs,
    ) -> Result<String, ProfileError> {
        let name = checked_name(name)?;
        let prefs = checked_prefs(prefs)?;
        self.name_is_free(&name, None)?;
        if self.saved.profiles.len() >= SERVER_BROWSER_PROFILES_MAX {
            return Err(ProfileError::Invalid(format!(
                "there are already {SERVER_BROWSER_PROFILES_MAX} profiles; delete one first"
            )));
        }
        let id = format!("bp_{}", uuid::Uuid::now_v7().simple());
        private_dir(&self.folder(&id))?;
        let mut next = self.saved.clone();
        next.profiles.push(ServerBrowserProfile {
            id: id.clone(),
            name,
            prefs,
            agents: false,
            created_at: Utc::now(),
        });
        self.save(next)?;
        Ok(id)
    }

    /// Changes a profile's name, preferences and whether agents may use it.
    pub fn update(
        &mut self,
        id: &str,
        name: &str,
        prefs: ServerBrowserPrefs,
        agents: bool,
    ) -> Result<(), ProfileError> {
        let name = checked_name(name)?;
        let prefs = checked_prefs(prefs)?;
        self.name_is_free(&name, Some(id))?;
        let mut next = self.saved.clone();
        let profile = next
            .profiles
            .iter_mut()
            .find(|profile| profile.id == id)
            .ok_or(ProfileError::Missing)?;
        profile.name = name;
        profile.prefs = prefs;
        profile.agents = agents;
        self.save(next)
    }

    /// Keep the current home page, name and agent policy even if a different
    /// device changed them after the person opened the import preview.
    pub fn import_prefs(
        &mut self,
        id: &str,
        mut prefs: ServerBrowserPrefs,
    ) -> Result<(), ProfileError> {
        let mut next = self.saved.clone();
        let profile = next
            .profiles
            .iter_mut()
            .find(|profile| profile.id == id)
            .ok_or(ProfileError::Missing)?;
        prefs.home_page = profile.prefs.home_page.clone();
        profile.prefs = checked_prefs(prefs)?;
        self.save(next)
    }

    /// Forgets a profile, then deletes its folder. The caller has stopped its
    /// browser.
    pub fn delete(&mut self, id: &str) -> Result<(), ProfileError> {
        if self.get(id).is_none() {
            return Err(ProfileError::Missing);
        }
        // The files first: a profile that is off the list but still on the
        // disk would keep sessions nobody can see.
        match std::fs::remove_dir_all(self.folder(id)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        let mut next = self.saved.clone();
        next.profiles.retain(|profile| profile.id != id);
        self.save(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rein_protocol::BrowserAppearance;

    fn prefs() -> ServerBrowserPrefs {
        ServerBrowserPrefs::default()
    }

    #[test]
    fn it_is_off_until_the_file_says_on() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!Profiles::load(dir.path()).enabled());
        std::fs::write(dir.path().join(FILE), b"not json").unwrap();
        assert!(!Profiles::load(dir.path()).enabled());
        let mut profiles = Profiles::load(dir.path());
        profiles.set_enabled(true).unwrap();
        assert!(Profiles::load(dir.path()).enabled());
    }

    #[test]
    fn a_new_profile_is_empty_and_closed_to_agents() {
        let dir = tempfile::tempdir().unwrap();
        let mut profiles = Profiles::load(dir.path());
        let id = profiles.create(" Work ", prefs()).unwrap();
        let folder = profiles.folder(&id);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
        let again = Profiles::load(dir.path());
        let profile = again.get(&id).unwrap();
        assert_eq!((profile.name.as_str(), profile.agents), ("Work", false));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&folder).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    #[test]
    fn an_import_keeps_changes_made_after_the_preview() {
        let dir = tempfile::tempdir().unwrap();
        let mut profiles = Profiles::load(dir.path());
        let id = profiles.create("Old", prefs()).unwrap();
        profiles.update(&id, "Old", prefs(), true).unwrap();
        let mut current = prefs();
        current.home_page = Some("https://example.org/".into());
        profiles.update(&id, "Renamed", current, false).unwrap();
        let mut imported = prefs();
        imported.language = Some("de-DE".into());
        profiles.import_prefs(&id, imported).unwrap();
        let saved = Profiles::load(dir.path());
        let profile = saved.get(&id).unwrap();
        assert_eq!(profile.name, "Renamed");
        assert!(!profile.agents);
        assert_eq!(
            profile.prefs.home_page.as_deref(),
            Some("https://example.org/")
        );
        assert_eq!(profile.prefs.language.as_deref(), Some("de-DE"));
    }

    #[test]
    fn names_are_one_of_a_kind_and_preferences_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        let mut profiles = Profiles::load(dir.path());
        let id = profiles.create("Work", prefs()).unwrap();
        for name in ["", "work", "Private", &"x".repeat(41)] {
            assert!(profiles.create(name, prefs()).is_err(), "{name:?}");
        }
        // Its own name is not taken by itself.
        profiles.update(&id, "WORK", prefs(), true).unwrap();
        for bad in [
            ServerBrowserPrefs {
                language: Some("--no-sandbox".into()),
                ..prefs()
            },
            ServerBrowserPrefs {
                time_zone: Some("Mars/Base".into()),
                ..prefs()
            },
            ServerBrowserPrefs {
                home_page: Some("https://ann:pw@example.com".into()),
                ..prefs()
            },
        ] {
            assert!(profiles.update(&id, "Work", bad, false).is_err());
        }
        assert!(
            profiles.get(&id).unwrap().agents,
            "a refused change changes nothing"
        );
        let good = checked_prefs(ServerBrowserPrefs {
            language: Some(" de-DE ".into()),
            time_zone: Some("Europe/Berlin".into()),
            appearance: BrowserAppearance::Dark,
            home_page: Some(" ".into()),
        })
        .unwrap();
        assert_eq!(good.language.as_deref(), Some("de-DE"));
        assert_eq!(good.home_page, None);
    }

    #[test]
    fn deleting_a_profile_deletes_what_it_kept_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let mut profiles = Profiles::load(dir.path());
        let (gone, kept) = (
            profiles.create("A", prefs()).unwrap(),
            profiles.create("B", prefs()).unwrap(),
        );
        std::fs::write(profiles.folder(&gone).join("state"), b"x").unwrap();
        profiles.delete(&gone).unwrap();
        assert!(!profiles.folder(&gone).exists() && profiles.folder(&kept).exists());
        assert_eq!(profiles.delete("../.."), Err(ProfileError::Missing));
    }

    /// A folder is named after the id, so an id from an edited file that is
    /// not one of ours is dropped.
    #[test]
    fn an_edited_file_cannot_point_a_profile_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let saved = serde_json::json!({"enabled": true, "profiles": [{
            "id": "../../home", "name": "X", "prefs": {"appearance": "system"},
            "agents": true, "created_at": "2026-12-26T00:00:00Z"
        }]});
        std::fs::write(dir.path().join(FILE), saved.to_string()).unwrap();
        let profiles = Profiles::load(dir.path());
        assert!(profiles.enabled() && profiles.list().is_empty());
    }
}
