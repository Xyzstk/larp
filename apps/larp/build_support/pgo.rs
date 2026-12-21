//! Recognizes rustc's profile-generation option in Cargo's encoded flags.

/// Enables the tested Windows MSVC training hook only for Cargo-wide rustflags.
/// Flags added only to `cargo rustc -- ...` are not visible to the build script.
pub(super) fn training_hook(os: Option<&str>, env: Option<&str>, flags: Option<&str>) -> bool {
    os == Some("windows") && env == Some("msvc") && flags.is_some_and(profile_generate)
}

fn profile_generate(encoded: &str) -> bool {
    let mut args = encoded.split('\u{1f}');
    while let Some(arg) = args.next() {
        let option = if arg == "-C" || arg == "--codegen" {
            args.next()
        } else {
            arg.strip_prefix("-C")
                .or_else(|| arg.strip_prefix("--codegen="))
        };
        if let Some(option) = option
            && option.split('=').next() == Some("profile-generate")
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{profile_generate, training_hook};

    #[test]
    fn shutdown_hook_is_msvc_training_only() {
        let flags = Some("-Cprofile-generate");
        assert!(training_hook(Some("windows"), Some("msvc"), flags));
        for env in [Some("gnu"), Some("gnullvm"), None] {
            assert!(!training_hook(Some("windows"), env, flags));
        }
        assert!(!training_hook(Some("linux"), Some("gnu"), flags));
        assert!(!training_hook(Some("windows"), Some("msvc"), None));
        assert!(!training_hook(
            Some("windows"),
            Some("msvc"),
            Some("-Cprofile-use=merged.profdata")
        ));
    }

    #[test]
    fn only_codegen_profile_generation_enables_the_hook() {
        for flags in [
            "-Cprofile-generate",
            "-C\u{1f}profile-generate=C:/a b",
            "--codegen\u{1f}profile-generate=C:/a b",
            "--codegen=profile-generate=C:/a b",
            "-Copt-level=3\u{1f}-Cprofile-generate=C:/a b",
        ] {
            assert!(profile_generate(flags), "{flags:?}");
        }
        for flags in [
            "",
            "-C",
            "-Cprofile-use=C:/profile-generate",
            "-Clink-arg=profile-generate",
            "--cfg\u{1f}profile-generate",
            "profile-generate",
            "-Cprofile-generate-extra",
        ] {
            assert!(!profile_generate(flags), "{flags:?}");
        }
    }
}
