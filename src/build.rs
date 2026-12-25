//! Recognizing directories that a build makes again.

use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// The file by which a program marks a directory as a cache.
/// See <https://bford.info/cachedir/>.
pub(crate) const CACHE_TAG: &str = "CACHEDIR.TAG";
const CACHE_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// What a kind of build directory is known by.
struct Kind {
    name: &'static str,
    /// One of these lies next to it. A star stands for any start of a name.
    beside: &'static [&'static str],
    /// The files that its program puts directly into it.
    files: &'static [&'static str],
}

const KINDS: [Kind; 12] = [
    Kind {
        name: "node_modules",
        beside: &["package.json"],
        files: &[
            ".package-lock.json",
            ".yarn-integrity",
            ".yarn-state.yml",
            ".modules.yaml",
            ".pnpm-workspace-state.json",
            ".pnpm-workspace-state-v1.json",
        ],
    },
    Kind {
        name: "target",
        beside: &["Cargo.toml"],
        files: &[
            ".rustc_info.json",
            ".rustdoc_fingerprint.json",
            ".future-incompat-report.json",
        ],
    },
    Kind {
        name: "target",
        beside: &["pom.xml"],
        files: &["*.jar", "*.war", "*.jar.original"],
    },
    Kind {
        name: "build",
        beside: &["build.gradle", "build.gradle.kts"],
        files: &[],
    },
    Kind {
        name: ".gradle",
        beside: &[
            "build.gradle",
            "build.gradle.kts",
            "settings.gradle",
            "settings.gradle.kts",
        ],
        files: &["file-system.probe"],
    },
    Kind {
        name: ".next",
        beside: &["package.json"],
        files: &["*.json", "*.js", "BUILD_ID", "trace", "trace-build"],
    },
    Kind {
        name: ".build",
        beside: &["Package.swift"],
        files: &["*.yaml", "workspace-state.json", ".lock"],
    },
    Kind {
        name: "obj",
        beside: &["*.csproj", "*.fsproj", "*.vbproj"],
        files: &[
            "project.assets.json",
            "project.nuget.cache",
            "*.nuget.dgspec.json",
            "*.nuget.g.props",
            "*.nuget.g.targets",
        ],
    },
    Kind {
        name: "bin",
        beside: &["*.csproj", "*.fsproj", "*.vbproj"],
        files: &[],
    },
    Kind {
        name: "vendor",
        beside: &["composer.json"],
        files: &["autoload.php"],
    },
    Kind {
        name: "_build",
        beside: &["mix.exs"],
        files: &[],
    },
    Kind {
        name: ".tox",
        beside: &["tox.ini", "pyproject.toml", "setup.cfg"],
        files: &[".tox-info.json"],
    },
];

const MARKED_FILES: &[&str] = &[
    ".rustc_info.json",
    ".rustdoc_fingerprint.json",
    ".future-incompat-report.json",
    "README.md",
    "missing_stubs",
    "pyvenv.cfg",
    ".lock",
];
const ANYWHERE: [&str; 3] = [CACHE_TAG, ".gitignore", ".DS_Store"];

/// The files that belong directly in a build directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Expected(&'static [&'static str]);

impl Expected {
    /// Whether the program that made the directory also made this file. Any
    /// other may be something a person put there.
    pub(crate) fn has(self, name: &OsStr) -> bool {
        self.0
            .iter()
            .chain(&ANYWHERE)
            .any(|pattern| fits(pattern, name))
    }
}

/// Tells whether a build makes this directory again, by its name and what lies
/// in it and next to it. The name alone is not enough.
pub(crate) fn recognize(directory: &Path) -> Option<Expected> {
    if is_marked(directory) {
        return Some(Expected(MARKED_FILES));
    }
    let name = directory.file_name()?;
    if directory.join("pyvenv.cfg").is_file() && directory.join("bin").is_dir() {
        return Some(Expected(MARKED_FILES));
    }
    if name == "__pycache__" {
        return Some(Expected(&["*.pyc", "*.nbi", "*.nbc"]));
    }
    let mut kinds = KINDS.iter().filter(|kind| name == kind.name).peekable();
    kinds.peek()?;
    let beside: Vec<_> = fs::read_dir(directory.parent()?)
        .ok()?
        .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
        .collect();
    kinds
        .find(|kind| {
            let known = |name: &OsStr| kind.beside.iter().any(|pattern| fits(pattern, name));
            beside.iter().any(|name| known(name))
        })
        .map(|kind| Expected(kind.files))
}

fn is_marked(directory: &Path) -> bool {
    let mut start = [0; CACHE_SIGNATURE.len()];
    fs::File::open(directory.join(CACHE_TAG))
        .and_then(|mut file| file.read_exact(&mut start))
        .is_ok_and(|()| start == CACHE_SIGNATURE)
}

fn fits(pattern: &str, name: &OsStr) -> bool {
    match pattern.strip_prefix('*') {
        Some(end) => name.as_bytes().ends_with(end.as_bytes()),
        None => name == pattern,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_alone_is_not_enough() {
        let root = tempfile::tempdir().unwrap();
        let modules = root.path().join("node_modules");
        fs::create_dir(&modules).unwrap();
        assert_eq!(recognize(&modules), None);
        fs::write(root.path().join("package.json"), "{}").unwrap();
        let expected = recognize(&modules).unwrap();
        assert!(expected.has(OsStr::new(".package-lock.json")));
        assert!(!expected.has(OsStr::new(".env")));
    }

    #[test]
    fn a_tag_needs_its_signature() {
        let root = tempfile::tempdir().unwrap();
        let tag = root.path().join(CACHE_TAG);
        fs::write(&tag, "mine").unwrap();
        assert_eq!(recognize(root.path()), None);
        fs::write(&tag, CACHE_SIGNATURE).unwrap();
        assert!(recognize(root.path()).is_some_and(|expected| !expected.has(OsStr::new("dev.db"))));
    }

    #[test]
    fn knows_the_other_kinds() {
        let root = tempfile::tempdir().unwrap();
        let make = |path: &str| {
            let path = root.path().join(path);
            fs::create_dir_all(&path).unwrap();
            path
        };
        let environment = make("env");
        make("env/bin");
        fs::write(environment.join("pyvenv.cfg"), "").unwrap();
        assert!(recognize(&environment).is_some());
        assert!(
            recognize(&make("__pycache__"))
                .is_some_and(|expected| !expected.has(OsStr::new("a.py")))
        );
        let objects = make("obj");
        assert_eq!(recognize(&objects), None);
        fs::write(root.path().join("App.csproj"), "").unwrap();
        assert!(recognize(&objects).is_some());
    }
}
