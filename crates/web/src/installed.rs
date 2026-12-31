//! Choose the browser program for sign-in: the system default when it can be
//! controlled, else the first supported one installed. Only the program is
//! shared with the user's own browser, never its profile.
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Engine {
    /// Chrome DevTools Protocol over an inherited pipe.
    Chromium,
    /// WebDriver BiDi over a loopback WebSocket.
    Firefox,
}

/// App bundles and the executable inside them, in fallback order.
#[cfg(target_os = "macos")]
const BUNDLES: [(&str, &str, Engine); 10] = [
    ("Google Chrome.app", "Google Chrome", Engine::Chromium),
    ("Chromium.app", "Chromium", Engine::Chromium),
    ("Microsoft Edge.app", "Microsoft Edge", Engine::Chromium),
    ("Brave Browser.app", "Brave Browser", Engine::Chromium),
    ("Vivaldi.app", "Vivaldi", Engine::Chromium),
    ("Helium.app", "Helium", Engine::Chromium),
    ("Firefox.app", "firefox", Engine::Firefox),
    ("Zen.app", "zen", Engine::Firefox),
    ("LibreWolf.app", "librewolf", Engine::Firefox),
    ("Floorp.app", "floorp", Engine::Firefox),
];

#[cfg(target_os = "macos")]
pub(super) fn find() -> Option<(Engine, PathBuf)> {
    default_bundle()
        .and_then(|bundle| supported(&bundle))
        .or_else(|| {
            BUNDLES
                .iter()
                .find_map(|(name, ..)| supported(&Path::new("/Applications").join(name)))
        })
}

#[cfg(target_os = "macos")]
fn supported(bundle: &Path) -> Option<(Engine, PathBuf)> {
    let name = bundle.file_name()?.to_str()?;
    let (_, program, engine) = BUNDLES.iter().find(|(known, ..)| *known == name)?;
    let program = bundle.join("Contents/MacOS").join(program);
    program.is_file().then_some((*engine, program))
}

/// The app Launch Services opens for an HTTPS link.
#[cfg(target_os = "macos")]
fn default_bundle() -> Option<PathBuf> {
    use core_foundation::{
        base::TCFType,
        error::CFErrorRef,
        string::CFString,
        url::{CFURL, CFURLCreateWithString, CFURLRef},
    };

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn LSCopyDefaultApplicationURLForURL(
            url: CFURLRef,
            roles: u32,
            error: *mut CFErrorRef,
        ) -> CFURLRef;
    }
    const ROLES_ALL: u32 = u32::MAX;

    let link = CFString::from_static_string("https://login.microsoftonline.com/");
    // SAFETY: Both functions follow the Core Foundation create rule, so each
    // non-null result is owned here. Null results are checked before wrapping,
    // and a null error pointer is allowed.
    unsafe {
        let url = CFURLCreateWithString(
            std::ptr::null(),
            link.as_concrete_TypeRef(),
            std::ptr::null(),
        );
        if url.is_null() {
            return None;
        }
        let url = CFURL::wrap_under_create_rule(url);
        let app = LSCopyDefaultApplicationURLForURL(
            url.as_concrete_TypeRef(),
            ROLES_ALL,
            std::ptr::null_mut(),
        );
        if app.is_null() {
            return None;
        }
        CFURL::wrap_under_create_rule(app).to_path()
    }
}

#[cfg(not(target_os = "macos"))]
pub(super) fn find() -> Option<(Engine, PathBuf)> {
    [
        ("/usr/bin/google-chrome", Engine::Chromium),
        ("/usr/bin/chromium", Engine::Chromium),
        ("/usr/bin/chromium-browser", Engine::Chromium),
        ("/usr/bin/firefox", Engine::Firefox),
    ]
    .into_iter()
    .find(|(path, _)| Path::new(path).is_file())
    .map(|(path, engine)| (engine, path.into()))
}

/// Any installed browser of `engine`, whatever the default is.
#[cfg(test)]
pub(super) fn any(engine: Engine) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    return BUNDLES
        .iter()
        .filter_map(|(name, ..)| supported(&Path::new("/Applications").join(name)))
        .find_map(|(found, path)| (found == engine).then_some(path));
    #[cfg(not(target_os = "macos"))]
    find().and_then(|(found, path)| (found == engine).then_some(path))
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn only_known_bundles_with_a_program_are_supported() {
        let dir = tempfile::tempdir().unwrap();
        let zen = dir.path().join("Zen.app");
        assert_eq!(supported(&zen), None);
        std::fs::create_dir_all(zen.join("Contents/MacOS")).unwrap();
        let program = zen.join("Contents/MacOS/zen");
        std::fs::write(&program, "").unwrap();
        assert_eq!(supported(&zen), Some((Engine::Firefox, program)));
        assert_eq!(supported(Path::new("/Applications/Safari.app")), None);
    }

    #[test]
    fn launch_services_reports_a_default_browser_bundle() {
        // CI images may have none. When there is one, it must be a bundle path.
        if let Some(bundle) = default_bundle() {
            assert_eq!(bundle.extension().and_then(|e| e.to_str()), Some("app"));
        }
    }
}
