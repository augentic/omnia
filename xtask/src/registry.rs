//! The wasm-pkg registry that `.wkg-config.toml` routes the `omnia:*` packages to.
//!
//! A release is compared with the tree as WIT text, so metadata alone is never
//! a change. A version the registry does not hold yet is also compared with the
//! nearest published versions in its series: a guest built against the earlier
//! must load against the later. Credentials come from
//! `WKG_REGISTRY_GHCR_IO_AUTH_BEARER` or the Docker credential store
//! (`docker login ghcr.io`), as with `wkg`.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::{fmt, fs};

use anyhow::{Context, Result, anyhow};
use futures::TryStreamExt;
use futures::future::try_join_all;
use tokio::runtime::Runtime;
use wasm_pkg_client::{Client, Config, Error, PackageRef, PublishOpts, Version, VersionInfo};
use wit_component::WitPrinter;
use wit_parser::{PackageName, Resolve, Span, WorldId};

// a `wasm_pkg_client::Error` prints its source, so each folds into one message
// rather than an anyhow chain that would print it twice
pub struct Registry {
    client: Client,
    runtime: Runtime,
    config: PathBuf,
}

impl Registry {
    pub fn open(config: &Path) -> Result<Self> {
        let text = fs::read_to_string(config)
            .with_context(|| format!("cannot read {}", config.display()))?;
        let client = Client::new(Config::from_toml(&text)?);
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        Ok(Self {
            client,
            runtime,
            config: config.to_owned(),
        })
    }

    // each package beside its release, all fetched at once
    pub fn releases(&self, packages: Vec<(PackageName, Vec<u8>)>) -> Result<Vec<Release>> {
        let releases = packages.into_iter().map(|(package, wasm)| self.release(package, wasm));
        self.runtime.block_on(try_join_all(releases))
    }

    pub fn publish(&self, release: &Release) -> Result<()> {
        let data = Box::pin(Cursor::new(release.wasm.clone()));
        // the client's own check refuses an added import
        let opts = PublishOpts {
            skip_semver_check: true,
            ..PublishOpts::default()
        };
        self.runtime
            .block_on(self.client.publish_release_data(data, opts))
            .map_err(|err| anyhow!("cannot publish {}: {err}", release.package))?;
        Ok(())
    }

    async fn release(&self, package: PackageName, wasm: Vec<u8>) -> Result<Release> {
        let unread = |err: Error| {
            anyhow!(
                "{package}: no release could be read through the registry {} routes it to: {err}",
                self.config.display()
            )
        };
        let reference: PackageRef = format!("{}:{}", package.namespace, package.name).parse()?;
        let version =
            package.version.clone().with_context(|| format!("{package} has no version"))?;

        // absent when the registry lists no such package, or no such version of it
        let versions = match self.client.list_all_versions(&reference).await {
            Ok(versions) => versions,
            Err(err) if registry_absent(&err) => return Ok(Release::absent(package, wasm)),
            Err(err) => return Err(unread(err)),
        };
        if !versions.iter().any(|info| info.version == version) {
            let state = self.additive(&reference, &version, &wasm, &versions).await?;
            return Ok(Release { package, wasm, state });
        }

        let Some(published) = self.component(&reference, &version).await? else {
            return Ok(Release::absent(package, wasm));
        };
        let state = State::compare(&wit(&published)?, &wit(&wasm)?);
        Ok(Release { package, wasm, state })
    }

    // a guest of the earlier version in each pair must load against the later.
    // the tree's version stays `Absent` when it does, so publish still writes it.
    async fn additive(
        &self, reference: &PackageRef, version: &Version, wasm: &[u8], versions: &[VersionInfo],
    ) -> Result<State> {
        let (earlier, later) = neighbors(version, versions);
        let mut published = Vec::new();
        let mut detail = Vec::new();
        if let Some(earlier) = earlier {
            let bytes = self.listed(reference, &earlier).await?;
            if let Some(reason) = guest_loads(&bytes, wasm)? {
                published.push(earlier.to_string());
                detail.push(reason);
            }
        }
        if let Some(later) = later {
            let bytes = self.listed(reference, &later).await?;
            if let Some(reason) = guest_loads(wasm, &bytes)? {
                published.push(later.to_string());
                detail.push(reason);
            }
        }
        if published.is_empty() {
            Ok(State::Absent)
        } else {
            Ok(State::Breaks {
                published,
                detail: detail.join("\n"),
            })
        }
    }

    async fn listed(&self, reference: &PackageRef, version: &Version) -> Result<Vec<u8>> {
        self.component(reference, version)
            .await?
            .with_context(|| format!("{reference}@{version} was listed, then could not be read"))
    }

    // `None` when the registry reports the version absent
    async fn component(
        &self, reference: &PackageRef, version: &Version,
    ) -> Result<Option<Vec<u8>>> {
        let unread = |err: Error| {
            anyhow!(
                "{reference}@{version}: no release could be read through the registry {} routes \
                 it to: {err}",
                self.config.display()
            )
        };
        let release = match self.client.get_release(reference, version).await {
            Ok(release) => release,
            Err(err) if registry_absent(&err) => return Ok(None),
            Err(err) => return Err(unread(err)),
        };
        let bytes = self
            .client
            .stream_content(reference, &release)
            .await
            .map_err(unread)?
            .try_fold(Vec::new(), |mut published, chunk| async move {
                published.extend_from_slice(&chunk);
                Ok(published)
            })
            .await
            .map_err(unread)?;
        Ok(Some(bytes))
    }
}

// the absent states `wkg get` used to read out of its stderr
fn registry_absent(err: &Error) -> bool {
    match err {
        Error::PackageNotFound | Error::VersionNotFound(_) => true,
        err => {
            let message = format!("{err:#}").to_ascii_lowercase();
            ["manifest unknown", "name unknown", "package not found", "version not found"]
                .iter()
                .any(|needle| message.contains(needle))
        }
    }
}

// `None` when a guest built against `earlier` loads against `later`.
// `later` may import more and export less than `earlier`.
fn guest_loads(earlier: &[u8], later: &[u8]) -> Result<Option<String>> {
    let (earlier_resolve, earlier_worlds) = package_worlds(earlier)?;
    let (later_resolve, later_worlds) = package_worlds(later)?;
    let mut reasons = Vec::new();
    for (name, earlier_world) in earlier_worlds {
        let Some(later_world) =
            later_worlds.iter().find_map(|(world, id)| (world == &name).then_some(*id))
        else {
            reasons.push(format!("world `{name}` was removed"));
            continue;
        };
        let mut merged = earlier_resolve.clone();
        let later_world =
            merged.merge(later_resolve.clone())?.map_world(later_world, Span::default())?;
        if let Err(err) = wit_component::semver_check(merged, earlier_world, later_world) {
            reasons.push(format!("world `{name}`: {err:#}"));
        }
    }
    if reasons.is_empty() { Ok(None) } else { Ok(Some(reasons.join("\n"))) }
}

fn package_worlds(wasm: &[u8]) -> Result<(Resolve, Vec<(String, WorldId)>)> {
    let decoded = wit_component::decode(wasm).context("cannot decode the release")?;
    let package = decoded.package();
    let resolve = decoded.resolve().clone();
    let worlds =
        resolve.packages[package].worlds.iter().map(|(name, id)| (name.clone(), *id)).collect();
    Ok((resolve, worlds))
}

// the nearest published versions below and above `version` on its track:
// `0.Y.*` below 1.0, `X.*` from 1.0, and `0.0.Z` only itself
fn neighbors(version: &Version, versions: &[VersionInfo]) -> (Option<Version>, Option<Version>) {
    let mut earlier: Option<Version> = None;
    let mut later: Option<Version> = None;
    for info in versions {
        if !same_series(version, &info.version) || info.version == *version {
            continue;
        }
        if info.version < *version {
            earlier = Some(match &earlier {
                Some(best) if *best > info.version => best.clone(),
                _ => info.version.clone(),
            });
        } else {
            later = Some(match &later {
                Some(best) if *best < info.version => best.clone(),
                _ => info.version.clone(),
            });
        }
    }
    (earlier, later)
}

const fn same_series(version: &Version, other: &Version) -> bool {
    if version.major > 0 {
        other.major == version.major
    } else if version.minor > 0 {
        other.major == 0 && other.minor == version.minor
    } else {
        other.major == 0 && other.minor == 0 && other.patch == version.patch
    }
}

// the WIT text `wasm` encodes, with the packages it uses nested after it
fn wit(wasm: &[u8]) -> Result<String> {
    let decoded = wit_component::decode(wasm)?;
    let (resolve, main) = (decoded.resolve(), decoded.package());
    let nested: Vec<_> =
        resolve.packages.iter().map(|(id, _)| id).filter(|id| *id != main).collect();
    let mut printer = WitPrinter::default();
    printer.print(resolve, main, &nested)?;
    Ok(printer.output.into())
}

// a package the tree builds, as `wasm`, beside the state of its release
pub struct Release {
    pub package: PackageName,
    pub wasm: Vec<u8>,
    pub state: State,
}

impl Release {
    const fn absent(package: PackageName, wasm: Vec<u8>) -> Self {
        Self {
            package,
            wasm,
            state: State::Absent,
        }
    }
}

impl fmt::Display for Release {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.package, self.state)
    }
}

pub enum State {
    Absent,
    Same,
    Differs { line: usize, published: String, tree: String },
    Breaks { published: Vec<String>, detail: String },
}

impl State {
    fn compare(published: &str, tree: &str) -> Self {
        if published == tree {
            return Self::Same;
        }
        let line = crate::parting_line(published, tree);
        let at = |text: &str| text.lines().nth(line - 1).unwrap_or_default().to_owned();
        Self::Differs {
            line,
            published: at(published),
            tree: at(tree),
        }
    }
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Absent => f.write_str("absent"),
            Self::Same => f.write_str("same"),
            Self::Differs {
                line,
                published,
                tree,
            } => {
                write!(f, "differs at line {line}\n  published: {published}\n  tree:      {tree}")
            }
            Self::Breaks { published, detail } => {
                write!(f, "breaks {}\n  {detail}", published.join(", "))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use wasm_pkg_client::{Error, Version, VersionInfo};

    use super::{neighbors, registry_absent};

    #[test]
    fn registry_absent_package_and_version_variants() {
        assert!(registry_absent(&Error::PackageNotFound));
        assert!(registry_absent(&Error::VersionNotFound(Version::parse("0.1.0").unwrap())));
    }

    // the needles `scripts/wit.sh` matched in `wkg get` stderr
    #[test]
    fn registry_absent_oci_stderr_needles() {
        for message in
            ["manifest unknown", "NAME UNKNOWN", "Package Not Found", "version not found: 0.1.0"]
        {
            let err = Error::RegistryError(anyhow::anyhow!(message));
            assert!(registry_absent(&err), "{message}");
        }
    }

    #[test]
    fn neighbors_series() {
        let at = |version: &str, listed: &[&str]| {
            let versions = listed
                .iter()
                .map(|version| VersionInfo {
                    version: Version::parse(version).unwrap(),
                    yanked: false,
                })
                .collect::<Vec<_>>();
            let (earlier, later) = neighbors(&Version::parse(version).unwrap(), &versions);
            (earlier.map(|version| version.to_string()), later.map(|version| version.to_string()))
        };

        assert_eq!(
            at("0.1.0", &["0.1.2", "0.1.5", "0.2.0", "1.0.0"]),
            (None, Some("0.1.2".into()))
        );
        assert_eq!(
            at("0.1.3", &["0.1.1", "0.1.2", "0.1.4", "0.2.0"]),
            (Some("0.1.2".into()), Some("0.1.4".into()))
        );
        assert_eq!(
            at("1.2.0", &["1.0.0", "1.3.0", "2.0.0", "0.1.0"]),
            (Some("1.0.0".into()), Some("1.3.0".into()))
        );
        assert_eq!(at("0.0.2", &["0.0.1", "0.0.3", "0.1.0"]), (None, None));
    }

    #[test]
    fn registry_absent_other_errors() {
        assert!(!registry_absent(&Error::CredentialError(anyhow::anyhow!("denied"))));
        assert!(!registry_absent(&Error::RegistryError(anyhow::anyhow!("connection reset"))));
    }
}
