use omnia_core::Digest;

/// A token for one stored state of a value, compared only for equality.
///
/// It changes whenever the stored bytes change. Two states that hold the
/// same bytes may share one.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Revision(String);

impl Revision {
    /// The revision of a state that holds `bytes`, for a backend that keeps
    /// no revision of its own.
    ///
    /// Two states that hold the same bytes share it.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Self(Digest::of(bytes).to_string())
    }

    /// The token as the guest sees it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for Revision {
    fn from(token: String) -> Self {
        Self(token)
    }
}

impl From<Revision> for String {
    fn from(revision: Revision) -> Self {
        revision.0
    }
}

/// What must hold for a write to take effect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Precondition {
    /// Nothing is stored under the name.
    Absent,
    /// What is stored under the name has this revision.
    Matches(Revision),
}

impl Precondition {
    /// Whether the precondition holds over `current`, the revision stored
    /// under the name, or `None` when nothing is stored there.
    #[must_use]
    pub fn holds(&self, current: Option<&Revision>) -> bool {
        match self {
            Self::Absent => current.is_none(),
            Self::Matches(revision) => current == Some(revision),
        }
    }
}
