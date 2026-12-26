//! Recognizing directories that a build makes again.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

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
    /// The directories that it puts directly into it.
    directories: Directories,
}

/// What may lie in a build directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Directories {
    /// The program names them after things of its own.
    Any,
    Named(&'static [&'static str]),
    /// The packages in the list that Composer keeps.
    Packages,
}

/// The directories that .NET makes, one for each configuration or platform.
const CONFIGURATIONS: &[&str] = &["AnyCPU", "ARM64", "Debug", "Release", "arm64", "x64", "x86"];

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
        directories: Directories::Any,
    },
    Kind {
        name: "target",
        beside: &["Cargo.toml"],
        files: &[
            ".rustc_info.json",
            ".rustdoc_fingerprint.json",
            ".future-incompat-report.json",
        ],
        directories: Directories::Any,
    },
    Kind {
        name: "target",
        beside: &["pom.xml"],
        files: &["*.jar", "*.war", "*.jar.original"],
        directories: Directories::Named(&[
            "antrun",
            "apidocs",
            "classes",
            "dependency",
            "failsafe-reports",
            "generated-sources",
            "generated-test-sources",
            "maven-archiver",
            "maven-status",
            "reports",
            "site",
            "surefire-reports",
            "test-classes",
        ]),
    },
    Kind {
        name: "build",
        beside: &["build.gradle", "build.gradle.kts"],
        files: &[],
        directories: Directories::Named(&[
            "bin",
            "classes",
            "compose",
            "distributions",
            "docs",
            "dokka",
            "generated",
            "install",
            "intermediates",
            "jacoco",
            "kotlin",
            "libs",
            "native",
            "outputs",
            "processedResources",
            "publications",
            "reports",
            "resources",
            "scripts",
            "test-results",
            "tmp",
        ]),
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
        directories: Directories::Any,
    },
    Kind {
        name: ".next",
        beside: &["package.json"],
        files: &["*.json", "*.js", "BUILD_ID", "trace", "trace-build"],
        directories: Directories::Any,
    },
    Kind {
        name: ".build",
        beside: &["Package.swift"],
        files: &["*.yaml", "workspace-state.json", ".lock"],
        directories: Directories::Any,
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
        directories: Directories::Named(CONFIGURATIONS),
    },
    Kind {
        name: "bin",
        beside: &["*.csproj", "*.fsproj", "*.vbproj"],
        files: &[],
        directories: Directories::Named(CONFIGURATIONS),
    },
    Kind {
        name: "vendor",
        beside: &["composer.json"],
        files: &["autoload.php"],
        directories: Directories::Packages,
    },
    Kind {
        name: "_build",
        beside: &["mix.exs"],
        files: &[],
        directories: Directories::Named(&["dev", "prod", "shared", "test"]),
    },
    Kind {
        name: ".tox",
        beside: &["tox.ini", "pyproject.toml", "setup.cfg"],
        files: &[".tox-info.json"],
        directories: Directories::Any,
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

/// What belongs directly in a build directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Expected {
    files: &'static [&'static str],
    directories: Directories,
}

impl Expected {
    const fn files(files: &'static [&'static str]) -> Self {
        Self {
            files,
            directories: Directories::Any,
        }
    }

    /// Everything in the directory that its program did not make, and that may
    /// be something a person put there.
    pub(crate) fn strangers(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
        let packages = match self.directories {
            Directories::Packages => packages(directory),
            _ => Vec::new(),
        };
        let mut strangers = Vec::new();
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let name = entry.file_name();
            if !entry.file_type()?.is_dir() {
                if !self.has_file(&name) {
                    strangers.push(entry.path());
                }
                continue;
            }
            match self.directories {
                Directories::Any => {}
                Directories::Named(names) => {
                    if !names.iter().any(|known| name == *known) {
                        strangers.push(entry.path());
                    }
                }
                Directories::Packages if name == "composer" || name == "bin" => {}
                Directories::Packages => {
                    for package in fs::read_dir(entry.path())? {
                        let package = package?;
                        let whole = Path::new(&name).join(package.file_name());
                        if !packages.contains(&whole) {
                            strangers.push(package.path());
                        }
                    }
                }
            }
        }
        Ok(strangers)
    }

    fn has_file(&self, name: &OsStr) -> bool {
        self.files
            .iter()
            .chain(&ANYWHERE)
            .any(|pattern| fits(pattern, name))
    }
}

/// The packages that Composer says it installed.
fn packages(directory: &Path) -> Vec<PathBuf> {
    let list = fs::read(directory.join("composer/installed.json")).unwrap_or_default();
    let list: serde_json::Value = serde_json::from_slice(&list).unwrap_or_default();
    // Before Composer 2 the list was the whole file.
    let packages = list.get("packages").unwrap_or(&list).as_array();
    let names = packages
        .into_iter()
        .flatten()
        .filter_map(|package| package["name"].as_str());
    names.map(PathBuf::from).collect()
}

/// Tells whether a build makes this directory again, by its name and what lies
/// in it and next to it. The name alone is not enough.
pub(crate) fn recognize(directory: &Path) -> Option<Expected> {
    if is_marked(directory) {
        return Some(Expected::files(MARKED_FILES));
    }
    let name = directory.file_name()?;
    if directory.join("pyvenv.cfg").is_file() && directory.join("bin").is_dir() {
        return Some(Expected::files(MARKED_FILES));
    }
    if name == "__pycache__" {
        return Some(Expected::files(&["*.pyc", "*.nbi", "*.nbc"]));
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
        .map(|kind| Expected {
            files: kind.files,
            directories: kind.directories,
        })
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
        assert!(expected.has_file(OsStr::new(".package-lock.json")));
        assert!(!expected.has_file(OsStr::new(".env")));
    }

    #[test]
    fn knows_what_a_program_did_not_make() {
        let root = tempfile::tempdir().unwrap();
        let make = |path: &str| {
            let path = root.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        };
        for file in [
            "build.gradle",
            "composer.json",
            "App.csproj",
            "build/libs/app.jar",
            "build/keystore/release.jks",
            "bin/Release/app.dll",
            "bin/scripts/deploy.sh",
            "vendor/autoload.php",
            "vendor/acme/tool/a.php",
            "vendor/acme/mine/lib.php",
            "vendor/mine/lib.php",
        ] {
            make(file);
        }
        make("vendor/composer/installed.json");
        let list = r#"{"packages": [{"name": "acme/tool"}]}"#;
        fs::write(root.path().join("vendor/composer/installed.json"), list).unwrap();
        for (directory, expected) in [
            ("build", vec!["build/keystore"]),
            ("bin", vec!["bin/scripts"]),
            ("vendor", vec!["vendor/acme/mine", "vendor/mine/lib.php"]),
        ] {
            let path = root.path().join(directory);
            let mut strangers = recognize(&path).unwrap().strangers(&path).unwrap();
            strangers.sort();
            let expected: Vec<_> = expected.iter().map(|path| root.path().join(path)).collect();
            assert_eq!(strangers, expected);
        }
    }

    #[test]
    fn a_tag_needs_its_signature() {
        let root = tempfile::tempdir().unwrap();
        let tag = root.path().join(CACHE_TAG);
        fs::write(&tag, "mine").unwrap();
        assert_eq!(recognize(root.path()), None);
        fs::write(&tag, CACHE_SIGNATURE).unwrap();
        assert!(
            recognize(root.path()).is_some_and(|expected| !expected.has_file(OsStr::new("dev.db")))
        );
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
                .is_some_and(|expected| !expected.has_file(OsStr::new("a.py")))
        );
        let objects = make("obj");
        assert_eq!(recognize(&objects), None);
        fs::write(root.path().join("App.csproj"), "").unwrap();
        assert!(recognize(&objects).is_some());
    }
}
