//! Per-guest grants: what of the deployment one guest reaches.

use std::fmt;

use anyhow::{Result, anyhow, bail};
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};

use crate::{egress, names};

/// What of the deployment one guest reaches: host variables, mounts, hosts,
/// other guests, and the packages it imports.
///
/// Each list either reaches everything of its kind or holds the entries it
/// reaches. A [`hosts`](Self::hosts) entry is a host pattern. Any other
/// entry is a whole name, or a prefix that ends in `*`, so `wasi:*` covers
/// every package of the `wasi` namespace.
///
/// - [`Grants::all`] reaches everything the deployment has. A guest that
///   declares no grants runs under it.
/// - A declared table starts from [`Grants::none`], so a list it omits
///   reaches nothing.
///
/// A builder method adds its entries to a list, and starts a list that
/// reached everything with them. A list is kept sorted and deduplicated, so
/// grants that list the same entries in another order are equal.
///
/// A mount is reached with the access the deployment gave it, or read-only
/// when a [`read_only_mounts`](Self::read_only_mounts) entry names it, even
/// if a [`mounts`](Self::mounts) entry names it too.
///
/// # Examples
///
/// ```
/// use omnia_core::Grants;
///
/// let grants = Grants::none().env(["ORDERS_*"]).mounts(["data"]);
/// assert!(grants.allows_env("ORDERS_URL"));
/// assert!(!grants.allows_env("HOME"));
/// assert!(!grants.allows_guest("pricing"));
/// assert!(!grants.allows_interface("wasi:http"));
///
/// let grants = grants.interfaces(["wasi:*"]);
/// assert!(grants.allows_interface("wasi:http"));
///
/// // the project is reached, and read-only whatever the deployment allows
/// let grants = Grants::none().read_only_mounts(["."]);
/// assert!(grants.allows_mount("."));
/// assert_eq!(grants.within(&Grants::none().mounts(["."])), grants);
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(from = "Table")]
pub struct Grants {
    env: Option<Vec<String>>,
    mounts: Option<Vec<String>>,
    // These patterns only restrict mounts reached by `mounts`.
    read_only: Vec<String>,
    hosts: Option<Vec<String>>,
    guests: Option<Vec<String>>,
    interfaces: Option<Vec<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountAccess {
    Inherit,
    ReadOnly,
}

impl Grants {
    /// Grants that reach everything the deployment has.
    #[must_use]
    pub const fn all() -> Self {
        Self {
            env: None,
            mounts: None,
            read_only: Vec::new(),
            hosts: None,
            guests: None,
            interfaces: None,
        }
    }

    /// Grants that reach no host variable, no mount, no host, no guest, and no package.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            env: Some(Vec::new()),
            mounts: Some(Vec::new()),
            read_only: Vec::new(),
            hosts: Some(Vec::new()),
            guests: Some(Vec::new()),
            interfaces: Some(Vec::new()),
        }
    }

    /// Lists `names` among the host variables these grants reach.
    ///
    /// The guest sees a host variable only when the deployment inherits it
    /// and this list names it. The runtime's own `RUST_LOG` and `NO_COLOR`
    /// reach the guest whatever the list says. The list holds the guest's
    /// `wasi:cli` environment alone: its `omnia:config` reads are held by
    /// [`interfaces`](Self::interfaces), and served by the config backend.
    #[must_use]
    pub fn env<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        add(&mut self.env, names);
        self
    }

    /// Lists `names` among the mounts these grants reach.
    ///
    /// The guest's sandbox preopens only the deployment's mounts the list
    /// names. They keep the deployment's access unless
    /// [`read_only_mounts`](Self::read_only_mounts) also names them.
    #[must_use]
    pub fn mounts<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        add(&mut self.mounts, names);
        self
    }

    /// Lists `names` among the mounts these grants reach read-only.
    ///
    /// Each entry is also listed in [`mounts`](Self::mounts). A mount it
    /// names reaches the guest read-only, however the deployment declares
    /// it and whatever another entry says: through its preopen, the
    /// `omnia:vcs` locations beneath it, and the `omnia:model` workspaces it
    /// lends. The guest loader still reads no component beneath a mount the
    /// deployment declares writable.
    #[must_use]
    pub fn read_only_mounts<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        let names: Vec<String> = names.into_iter().map(Into::into).collect();
        add(&mut self.mounts, names.iter().cloned());
        self.read_only.extend(names);
        self.read_only.sort_unstable();
        self.read_only.dedup();
        self
    }

    /// Lists `patterns` among the hosts these grants reach.
    ///
    /// An entry is `*` for every host name, a host name such as
    /// `api.example.com`, or `*.example.com` for that domain and every host
    /// beneath it. The list holds the host named by:
    ///
    /// - an outbound `wasi:http` request, and each redirect the default
    ///   backend follows for it;
    /// - an `egress` entry of a model worker grant;
    /// - each request and redirect of a fetch from the registry a plugin load
    ///   names;
    /// - each address an `omnia:vcs` clone, fetch, or push dials, and each
    ///   redirect its backend follows.
    ///
    /// Under a list the guest reaches plain host names alone, so an IP
    /// address in any spelling, or a name that ends in `.`, matches no entry,
    /// `*` included. Names compare without regard to ASCII case.
    #[must_use]
    pub fn hosts<S: Into<String>>(mut self, patterns: impl IntoIterator<Item = S>) -> Self {
        let patterns = patterns.into_iter().map(|pattern| pattern.into().to_ascii_lowercase());
        add(&mut self.hosts, patterns);
        self
    }

    /// Lists `names` among the guests these grants reach.
    ///
    /// An entry is `*`, a guest name such as `pricing`, or a prefix of one
    /// that ends in `*`. The list holds the guest named by:
    ///
    /// - each link call the guest makes, before its target loads;
    /// - each guest loader load, by the name the loaded guest runs under.
    #[must_use]
    pub fn guests<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        add(&mut self.guests, names);
        self
    }

    /// Lists `packages` among the packages these grants reach.
    ///
    /// An entry is `*`, a package such as `wasi:http` or `acme:pricing`, or
    /// a prefix of one that ends in `*`. Admission refuses a component that
    /// imports a function or a resource from a package the list does not
    /// reach. An import of types alone needs no entry.
    #[must_use]
    pub fn interfaces<S: Into<String>>(mut self, packages: impl IntoIterator<Item = S>) -> Self {
        add(&mut self.interfaces, packages);
        self
    }

    /// Whether these grants reach the host variable `name`.
    #[must_use]
    pub fn allows_env(&self, name: &str) -> bool {
        allows(self.env.as_deref(), name)
    }

    /// Whether these grants reach the mount `name`.
    #[must_use]
    pub fn allows_mount(&self, name: &str) -> bool {
        allows(self.mounts.as_deref(), name)
    }

    pub(crate) fn mount_access(&self, name: &str) -> Option<MountAccess> {
        if !self.allows_mount(name) {
            None
        } else if self.read_only.iter().any(|pattern| names::matches(pattern, name)) {
            Some(MountAccess::ReadOnly)
        } else {
            Some(MountAccess::Inherit)
        }
    }

    /// Whether these grants reach the host `host`, such as a request URL's host.
    #[must_use]
    pub fn allows_host(&self, host: &str) -> bool {
        self.hosts
            .as_deref()
            .is_none_or(|hosts| hosts.iter().any(|pattern| egress::matches_host(pattern, host)))
    }

    /// Whether these grants reach every host the [host pattern](crate::host_pattern) `entry` matches.
    ///
    /// A model worker's `egress` entry is one such pattern.
    #[must_use]
    pub fn covers_host(&self, entry: &str) -> bool {
        self.hosts
            .as_deref()
            .is_none_or(|hosts| hosts.iter().any(|pattern| egress::covers_host(pattern, entry)))
    }

    /// Whether these grants reach the guest `name`, such as a link call's target.
    #[must_use]
    pub fn allows_guest(&self, name: &str) -> bool {
        allows(self.guests.as_deref(), name)
    }

    /// Whether these grants reach the package `package`, such as `wasi:http`.
    #[must_use]
    pub fn allows_interface(&self, package: &str) -> bool {
        allows(self.interfaces.as_deref(), package)
    }

    /// Whether these grants reach everything, as [`Grants::all`] does.
    #[must_use]
    pub const fn is_all(&self) -> bool {
        self.env.is_none()
            && self.mounts.is_none()
            && self.hosts.is_none()
            && self.guests.is_none()
            && self.interfaces.is_none()
    }

    /// The grants that reach exactly what both these and `outer` reach.
    ///
    /// A list keeps no entry that another of its entries covers, so two
    /// narrowings that reach the same names are equal. Two lists with
    /// nothing in common narrow to an empty list, which reaches nothing. A
    /// mount either side reaches read-only stays read-only.
    #[must_use]
    pub fn within(&self, outer: &Self) -> Self {
        let meet_names = |inner: &Option<Vec<String>>, outer: &Option<Vec<String>>| {
            meet(inner.as_deref(), outer.as_deref(), names::narrower, names::covers)
        };
        let mounts = meet_names(&self.mounts, &outer.mounts);
        let restrictions = self.read_only.iter().chain(&outer.read_only).cloned().collect();
        let read_only = meet_names(&Some(restrictions), &mounts).unwrap_or_default();
        Self {
            env: meet_names(&self.env, &outer.env),
            mounts,
            read_only,
            hosts: meet(
                self.hosts.as_deref(),
                outer.hosts.as_deref(),
                egress::narrower_host,
                egress::covers_host,
            ),
            guests: meet_names(&self.guests, &outer.guests),
            interfaces: meet_names(&self.interfaces, &outer.interfaces),
        }
    }

    /// Checks every entry against the deployment the guest runs in.
    ///
    /// `mounts` are the names of the deployment's mounts, and `inherit` the
    /// host variables it inherits, each a whole name or a prefix that ends
    /// in `*`.
    ///
    /// # Errors
    ///
    /// Returns an error naming the first entry that:
    ///
    /// - in [`env`](Self::env), is not a variable [`pattern`](crate::env::pattern),
    ///   or reaches no variable `inherit` names;
    /// - in [`mounts`](Self::mounts), names none of `mounts`;
    /// - in [`hosts`](Self::hosts), is not `*` or a [host pattern](crate::host_pattern);
    /// - in [`guests`](Self::guests), is not `*`, a guest name, or a prefix of
    ///   one that ends in `*`;
    /// - in [`interfaces`](Self::interfaces), is not `*`, a package such as
    ///   `wasi:http`, or a prefix of one that ends in `*`.
    pub fn validate(&self, mounts: &[&str], inherit: &[String]) -> Result<()> {
        for entry in self.env.iter().flatten() {
            crate::env::pattern(entry).map_err(|error| anyhow!("`env` entry {error}"))?;
            if !inherit.iter().any(|inherited| names::narrower(entry, inherited).is_some()) {
                bail!("`env` entry `{entry}` reaches no variable the deployment inherits");
            }
        }
        for entry in self.mounts.iter().flatten() {
            if !mounts.iter().any(|mount| names::matches(entry, mount)) {
                bail!("`mounts` entry `{entry}` names no mount of the deployment");
            }
        }
        for entry in self.hosts.iter().flatten().filter(|entry| *entry != "*") {
            egress::host_pattern(entry).map_err(|why| anyhow!("`hosts` entry `{entry}` {why}"))?;
        }
        for entry in self.guests.iter().flatten() {
            if !is_guest_pattern(entry) {
                bail!(
                    "`guests` entry `{entry}` is not a guest name, or a prefix of one that ends \
                     in `*`"
                );
            }
        }
        for entry in self.interfaces.iter().flatten() {
            if names::is_label(entry) {
                bail!(
                    "`interfaces` entry `{entry}` is a namespace, not a package: write `{entry}:*` \
                     for every package in it"
                );
            }
            if !is_package_pattern(entry) {
                bail!(
                    "`interfaces` entry `{entry}` is not a package name (`wasi:http`), or a \
                     prefix of one that ends in `*`"
                );
            }
        }
        Ok(())
    }
}

fn add<S: Into<String>>(list: &mut Option<Vec<String>>, names: impl IntoIterator<Item = S>) {
    let list = list.get_or_insert_default();
    list.extend(names.into_iter().map(Into::into));
    list.sort_unstable();
    list.dedup();
}

fn allows(list: Option<&[String]>, name: &str) -> bool {
    list.is_none_or(|list| list.iter().any(|pattern| names::matches(pattern, name)))
}

// two patterns meet in the narrower of them, or not at all, so the meeting of
// two lists is exact
fn meet(
    inner: Option<&[String]>, outer: Option<&[String]>,
    narrower: for<'a> fn(&'a str, &'a str) -> Option<&'a str>, covers: fn(&str, &str) -> bool,
) -> Option<Vec<String>> {
    let met: Vec<&str> = match (inner, outer) {
        (None, None) => return None,
        (Some(list), None) | (None, Some(list)) => list.iter().map(String::as_str).collect(),
        (Some(inner), Some(outer)) => {
            inner.iter().flat_map(|a| outer.iter().filter_map(move |b| narrower(a, b))).collect()
        }
    };
    let mut list = None;
    add(
        &mut list,
        met.iter()
            .copied()
            .filter(|entry| !met.iter().any(|other| other != entry && covers(other, entry))),
    );
    list
}

// `*`, a guest name, or a prefix of one that ends in `*`, with no other `*`
fn is_guest_pattern(entry: &str) -> bool {
    let name = entry.strip_suffix('*').unwrap_or(entry);
    entry == "*" || !(name.is_empty() || name.contains('*'))
}

// `*`, a package of two WIT labels (`wasi:http`), or a prefix of one that
// ends in `*`
fn is_package_pattern(entry: &str) -> bool {
    let Some(prefix) = entry.strip_suffix('*') else {
        return names::is_wit_package(entry);
    };
    match prefix.split_once(':') {
        Some((namespace, package)) => names::is_label(namespace) && names::is_label_prefix(package),
        None => names::is_label_prefix(prefix),
    }
}

// A declared table: a list it omits reaches nothing.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    #[serde(default)]
    env: Vec<String>,
    #[serde(default)]
    mounts: Vec<MountEntry>,
    #[serde(default)]
    hosts: Vec<String>,
    #[serde(default)]
    guests: Vec<String>,
    #[serde(default)]
    interfaces: Vec<String>,
}

impl From<Table> for Grants {
    fn from(table: Table) -> Self {
        let (read_only, mounts): (Vec<MountEntry>, Vec<MountEntry>) =
            table.mounts.into_iter().partition(|entry| entry.read_only);
        Self::none()
            .env(table.env)
            .mounts(mounts.into_iter().map(|entry| entry.name))
            .read_only_mounts(read_only.into_iter().map(|entry| entry.name))
            .hosts(table.hosts)
            .guests(table.guests)
            .interfaces(table.interfaces)
    }
}

// A `mounts` entry: a name, or a table of the name and `writable = false`.
// An omitted `writable` is `false`, as it is in a `[[mount]]`, and `true` is
// refused, since a grant only lowers what the deployment gave.
struct MountEntry {
    name: String,
    read_only: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MountTable {
    name: String,
    #[serde(default)]
    writable: bool,
}

impl<'de> Deserialize<'de> for MountEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(MountEntryVisitor)
    }
}

struct MountEntryVisitor;

impl<'de> Visitor<'de> for MountEntryVisitor {
    type Value = MountEntry;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a mount name, or a table of `name` and `writable = false`")
    }

    fn visit_str<E: de::Error>(self, name: &str) -> Result<MountEntry, E> {
        Ok(MountEntry {
            name: name.to_owned(),
            read_only: false,
        })
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<MountEntry, A::Error> {
        let MountTable { name, writable } =
            MountTable::deserialize(MapAccessDeserializer::new(map))?;
        if writable {
            return Err(de::Error::custom(format!(
                "`mounts` entry `{name}` sets `writable = true`: a grant can only lower a \
                 mount's access, so name the mount alone for the access the deployment gave it"
            )));
        }
        Ok(MountEntry {
            name,
            read_only: true,
        })
    }
}

// Unit tests by design: validation and narrowing are pure functions of the
// grants and the deployment's names, and no one deployment reaches every
// shape they handle.
#[cfg(test)]
mod tests {
    use super::{Grants, MountAccess};

    #[test]
    fn shapes() {
        let mounts = ["data", "logs"];
        let inherit = ["ORDERS_*".to_owned(), "HOME".to_owned()];
        Grants::none()
            .env(["ORDERS_URL", "ORD*", "HOME", "*"])
            .mounts(["data", "lo*"])
            .hosts(["*", "*.example.com", "api.example.net", "localhost"])
            .guests(["*", "pricing", "acme:*", "acme:tool"])
            .interfaces(["*", "wasi:*", "wasi:http", "omnia-test:*", "acme:pri*", "wasi*"])
            .validate(&mounts, &inherit)
            .expect("every entry is valid");
        Grants::all().validate(&[], &[]).expect("no list holds an entry");

        let refused = [
            (Grants::none().mounts(["dta"]), "`mounts` entry `dta`"),
            (Grants::none().env(["ORDERS-URL"]), "`env` entry `ORDERS-URL`"),
            (Grants::none().env(["PATH"]), "`env` entry `PATH` reaches no variable"),
            (Grants::none().interfaces(["wasi"]), "write `wasi:*`"),
        ];
        for (grants, needle) in refused {
            let error = grants.validate(&mounts, &inherit).expect_err("an entry is refused");
            assert!(error.to_string().contains(needle), "{error}");
        }

        for entry in ["", "**", "a*b", "Wasi:Cli", "wasi:cli/environment", "wasi:cli@0.3.0"] {
            let error = Grants::none()
                .interfaces([entry])
                .validate(&mounts, &inherit)
                .expect_err("not a package pattern");
            assert!(
                error.to_string().starts_with(&format!("`interfaces` entry `{entry}` is not")),
                "{error}"
            );
        }

        for entry in ["", "**", "a*b", "*a"] {
            let error = Grants::none()
                .guests([entry])
                .validate(&mounts, &inherit)
                .expect_err("not a guest pattern");
            assert!(
                error.to_string().starts_with(&format!("`guests` entry `{entry}` is not")),
                "{error}"
            );
        }

        for (entry, why) in [
            ("127.0.0.1", "is an IP literal"),
            ("[::1]", "is an IP literal"),
            ("a.com:443", "carries a port"),
            ("https://a.com", "carries a scheme"),
            ("2130706433", "ends in a numeric label"),
            ("0x7f", "ends in a numeric label"),
            ("example.1", "ends in a numeric label"),
            ("example.0x", "ends in a numeric label"),
            ("example.com.", "is not a host name"),
        ] {
            let error = Grants::none()
                .hosts([entry])
                .validate(&mounts, &inherit)
                .expect_err("not a host pattern");
            assert!(
                error.to_string().starts_with(&format!("`hosts` entry `{entry}` {why}")),
                "{error}"
            );
        }
    }

    #[test]
    fn within_all() {
        let declared = Grants::none()
            .env(["ORDERS_*"])
            .hosts(["*.example.com"])
            .guests(["acme:*"])
            .interfaces(["wasi:*"]);
        assert_eq!(declared.within(&Grants::all()), declared);
        assert_eq!(Grants::all().within(&declared), declared);
        assert!(Grants::all().within(&Grants::all()).is_all());
    }

    #[test]
    fn within_lists() {
        let inner = Grants::none()
            .env(["ORDERS_*", "HOME", "PATH"])
            .mounts(["data"])
            .hosts(["*.example.com", "api.example.net"])
            .guests(["acme:*", "pricing"])
            .interfaces(["wasi:*"]);
        let outer = Grants::none()
            .env(["ORDERS_URL", "ORD*", "HOME*"])
            .mounts(["logs"])
            .hosts(["api.example.com", "*.cdn.example.com", "*.example.net", "example.org"])
            .guests(["acme:tool", "billing"])
            .interfaces(["wasi:http", "omnia:otel"]);
        let met = inner.within(&outer);

        // `ORDERS_URL` also meets `ORDERS_*`, which covers it, and the
        // disjoint `mounts` meet in the empty list `Grants::none()` holds
        assert_eq!(
            met,
            Grants::none()
                .env(["ORDERS_*", "HOME"])
                .hosts(["api.example.com", "*.cdn.example.com", "api.example.net"])
                .guests(["acme:tool"])
                .interfaces(["wasi:http"])
        );
        assert_eq!(outer.within(&inner), met);

        let any = Grants::none().hosts(["*"]);
        assert_eq!(any.within(&any), any);
        assert_eq!(
            any.within(&outer),
            Grants::none().hosts([
                "api.example.com",
                "*.cdn.example.com",
                "*.example.net",
                "example.org"
            ])
        );
    }

    #[test]
    fn within_read_only() {
        let outer = Grants::none().mounts(["data", "logs"]);
        let inner = Grants::none().mounts(["logs"]).read_only_mounts(["data", "cache"]);

        // `data` stays read-only from either side, and `cache`, which the
        // outer grants do not reach, leaves no read-only entry behind
        let met = Grants::none().mounts(["logs"]).read_only_mounts(["data"]);
        assert_eq!(inner.within(&outer), met);
        assert_eq!(outer.within(&inner), met);
        assert_eq!(met.mount_access("data"), Some(MountAccess::ReadOnly));
        assert_eq!(met.mount_access("logs"), Some(MountAccess::Inherit));
        assert_eq!(met.mount_access("cache"), None);

        // under a prefix, the read-only entry narrows to the mounts it meets
        let any = Grants::none().read_only_mounts(["*"]);
        assert_eq!(any.within(&outer), Grants::none().read_only_mounts(["data", "logs"]));
        assert_eq!(any.within(&Grants::all()), any);

        // read-only wins over a plain entry for the same mount
        let both = Grants::none().mounts(["*"]).read_only_mounts(["."]);
        assert_eq!(both.mount_access("."), Some(MountAccess::ReadOnly));
        assert_eq!(both.mount_access("data"), Some(MountAccess::Inherit));
    }

    #[test]
    fn within_mount_prefixes() {
        let caller = Grants::none().mounts(["*"]).read_only_mounts(["src*", "src-lib*"]);
        let plugins = Grants::none().mounts(["src-*", "out-bin*"]).read_only_mounts(["out-old*"]);
        let child = Grants::none().mounts(["src-lib*", "out-bin", "out-old"]);

        let met = caller.within(&plugins);
        assert_eq!(
            met,
            Grants::none().mounts(["out-bin*"]).read_only_mounts(["src-*", "out-old*"])
        );
        let nested = met.within(&child);
        assert_eq!(nested, caller.within(&plugins.within(&child)));
        assert_eq!(
            nested,
            Grants::none().mounts(["out-bin"]).read_only_mounts(["src-lib*", "out-old"])
        );
    }

    #[test]
    fn host_patterns() {
        let named = Grants::none().hosts(["*.Example.com", "api.example.net", "localhost"]);
        for host in ["example.com", "a.example.com", "A.B.EXAMPLE.com", "api.example.net"] {
            assert!(named.allows_host(host), "`{host}` is reached");
        }
        for host in ["badexample.com", "example.net", "x.api.example.net"] {
            assert!(!named.allows_host(host), "`{host}` is not reached");
        }
        for entry in ["example.com", "*.a.example.com", "api.example.net"] {
            assert!(named.covers_host(entry), "`{entry}` is covered");
        }
        for entry in ["*.example.net", "*.api.example.net", "*.com"] {
            assert!(!named.covers_host(entry), "`{entry}` is not covered");
        }

        let any = Grants::none().hosts(["*"]);
        assert!(any.allows_host("localhost") && any.covers_host("*.example.com"));
        assert!(Grants::all().allows_host("127.0.0.1"));

        // a URL parser drops a trailing dot before it reads a numeric last
        // label as an address, so a list reaches plain host names alone
        for host in [
            "127.0.0.1",
            "[::1]",
            "2130706433",
            "0x7f.1",
            "127.0.0.1.",
            "2130706433.",
            "localhost.",
            "a_b.example.com",
        ] {
            assert!(!any.allows_host(host), "`{host}` is not reached under `*`");
            assert!(!named.allows_host(host), "`{host}` is not reached under a named list");
        }
    }
}
