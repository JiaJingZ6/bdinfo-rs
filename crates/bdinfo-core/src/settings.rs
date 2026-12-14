//! Port of `BDInfo/BDInfoLibSettings.cs`.
//!
//! The C# original is a static class backed by a JSON file in isolated storage.
//! This port keeps the same fields and defaults but passes the settings around
//! explicitly instead of hiding them behind global mutable state, so tests can
//! pin behaviour without touching the filesystem.
//!
//! # Parsing semantics are unaffected by these values
//!
//! Enabling or disabling an option here never changes a decoded byte. It only
//! selects which playlists the report considers interesting, and whether stream
//! ordering is left as authored.

/// Analysis and filtering options, mirroring `BDInfoLibSettingsBase`.
///
/// The flags are independent on/off switches in the original type; kept flat.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    /// Include extended format tags (chroma, bit depth, HDR) in descriptions.
    pub extended_stream_diagnostics: bool,
    /// Prefer the interleaved `.ssif` when a stream file has one (3D discs).
    pub enable_ssif: bool,
    /// Hide playlists that loop over the same clip region twice.
    pub filter_looping_playlists: bool,
    /// Hide playlists shorter than [`Self::filter_short_playlists_value`].
    pub filter_short_playlists: bool,
    /// Minimum length in seconds for a playlist to be worth reporting.
    pub filter_short_playlists_value: f64,
    /// Keep the authored stream order instead of sorting by resolution/channels.
    pub keep_stream_order: bool,
}

impl Default for Settings {
    /// The defaults baked into the C# settings object.
    fn default() -> Self {
        Self {
            extended_stream_diagnostics: true,
            enable_ssif: true,
            filter_looping_playlists: true,
            filter_short_playlists: true,
            filter_short_playlists_value: 20.0,
            keep_stream_order: true,
        }
    }
}

impl Settings {
    /// Settings with every filter disabled, useful for tests and full dumps.
    #[must_use]
    pub const fn unfiltered() -> Self {
        Self {
            extended_stream_diagnostics: true,
            enable_ssif: true,
            filter_looping_playlists: false,
            filter_short_playlists: false,
            filter_short_playlists_value: 0.0,
            keep_stream_order: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_csharp_settings_object() {
        let s = Settings::default();
        assert!(s.extended_stream_diagnostics);
        assert!(s.enable_ssif);
        assert!(s.filter_looping_playlists);
        assert!(s.filter_short_playlists);
        assert!((s.filter_short_playlists_value - 20.0).abs() < f64::EPSILON);
        assert!(s.keep_stream_order);
    }
}
