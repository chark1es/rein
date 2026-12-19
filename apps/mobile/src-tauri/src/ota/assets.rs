//! The phone's asset provider (ADR-120).
//!
//! It replaces the context's embedded assets through `Context::set_assets` and
//! keeps them as the fallback. Tauri asks it for every page, script and image
//! the WebView loads from the app's own origin, so a bundle from disk runs
//! with the same origin, IPC, capabilities and Content-Security-Policy as the
//! built-in one.
//!
//! The choice is per bundle, never per file: while a downloaded bundle is
//! served, a file missing from it is missing (Tauri then falls back to
//! `index.html`, as it does for the built-in bundle). Mixing files from two
//! builds would load hashed chunks that do not belong together.

use std::borrow::Cow;
use std::sync::Arc;

use tauri::utils::assets::{AssetKey, AssetsIter, CspHash};
use tauri::{App, Assets, Manager, Runtime};

use super::Ota;
use super::files::{bundle_files, is_page, pick, read_bundle_file};

/// Assets served from the active downloaded bundle, or the built-in ones.
pub struct OtaAssets<R: Runtime> {
    embedded: Box<dyn Assets<R>>,
    ota: Arc<Ota>,
}

impl<R: Runtime> OtaAssets<R> {
    pub fn new(embedded: Box<dyn Assets<R>>, ota: Arc<Ota>) -> Self {
        Self { embedded, ota }
    }
}

impl<R: Runtime> Assets<R> for OtaAssets<R> {
    /// Runs once per process, after the app is built and before the setup
    /// hook creates the window, so the first page already comes from the
    /// bundle chosen here.
    fn setup(&self, app: &App<R>) {
        self.embedded.setup(app);
        match app.path().app_data_dir() {
            Ok(dir) => self.ota.launch(&dir),
            Err(error) => self
                .ota
                .note_error(format!("no app data folder for interface updates: {error}")),
        }
        app.manage(self.ota.clone());
    }

    fn get(&self, key: &AssetKey) -> Option<Cow<'_, [u8]>> {
        let serving = self.ota.serving_dir();
        let file = pick(serving.as_deref(), key.as_ref(), || self.embedded.get(key));
        // A downloaded bundle's page reached the WebView: from here a start
        // that never confirms counts against the bundle (ADR-120).
        if serving.is_some() && file.is_some() && is_page(key.as_ref()) {
            self.ota.note_page_served();
        }
        file
    }

    fn iter(&self) -> Box<AssetsIter<'_>> {
        match self.ota.serving_dir() {
            Some(dir) => Box::new(bundle_files(&dir).into_iter().filter_map(move |key| {
                let bytes = read_bundle_file(&dir, &key)?;
                Some((Cow::Owned(key), Cow::Owned(bytes)))
            })),
            None => self.embedded.iter(),
        }
    }

    /// The built-in bundle's hashes were computed at compile time from its own
    /// HTML and must not be applied to other HTML. A downloaded bundle needs
    /// none: staging refuses HTML with inline scripts (`archive::inline_script`),
    /// inline styles are allowed by `style-src 'unsafe-inline'`, and the hashes
    /// Tauri adds for external `.js` files are already allowed by
    /// `script-src 'self'`.
    fn csp_hashes(&self, html_path: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
        if self.ota.serving_dir().is_some() {
            Box::new(std::iter::empty())
        } else {
            self.embedded.csp_hashes(html_path)
        }
    }
}

/// Holds the context's asset slot for the moment between taking the embedded
/// assets out and putting the provider in; never serves anything.
pub struct Unset;

impl<R: Runtime> Assets<R> for Unset {
    fn get(&self, _key: &AssetKey) -> Option<Cow<'_, [u8]>> {
        None
    }

    fn iter(&self) -> Box<AssetsIter<'_>> {
        Box::new(std::iter::empty())
    }

    fn csp_hashes(&self, _html_path: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
        Box::new(std::iter::empty())
    }
}
