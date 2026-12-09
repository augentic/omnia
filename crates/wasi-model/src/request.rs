//! The request a backend receives, the checks the host holds it to, and
//! prompt shaping.

use std::collections::HashSet;
use std::fmt;

use omnia_core::{host_pattern, plain_subpath};

use crate::generated::omnia::model::completion;
use crate::{
    Effort, Error, Format, Generation, Grants, Location, Message, Role, Tool, WorkerGrant,
};

const RESERVED_TOOLS: &[&str] = &["read", "list", "write"];

/// A guest's request, as its backend receives it.
#[derive(Debug)]
pub struct Request {
    /// The name the guest opened the model by.
    pub model: String,
    /// Standing instructions, read before `messages`.
    pub system: Option<String>,
    /// The conversation so far, oldest first.
    pub messages: Vec<Message>,
    /// `None` takes the backend's defaults.
    pub generation: Option<Generation>,
    /// The shape the answer should take.
    pub format: Format,
    /// The tools the guest runs for the model.
    pub tools: Vec<Tool>,
    /// What the guest lends the completion.
    pub grants: Grants,
    /// Whether the guest judges each candidate through
    /// [`ToolHost::check`](crate::ToolHost::check).
    pub check: bool,
    /// Whether the guest asked for the commands the backend's worker ran.
    ///
    /// The host refuses such a request before the backend runs unless
    /// [`ModelClient::observes_worker`](crate::ModelClient::observes_worker)
    /// is `true`. A backend that serves one lists the commands in
    /// [`Answer::runs`](crate::Answer::runs), and may skip recording them
    /// where it is not set.
    pub observe: bool,
}

impl Request {
    pub(crate) fn new(name: String, request: completion::Request) -> Self {
        Self {
            model: name,
            system: request.system,
            messages: request.messages,
            generation: request.generation,
            format: request.format,
            tools: request.tools,
            grants: request.grants,
            check: request.check,
            observe: request.observe,
        }
    }

    pub(crate) fn tool_names(&self) -> Vec<String> {
        self.tools.iter().map(|tool| tool.name.clone()).collect()
    }

    // the request's own shape, before the guest's grants are read
    pub(crate) fn validate(&self) -> Result<(), Error> {
        let mut names = HashSet::new();
        for tool in &self.tools {
            if RESERVED_TOOLS.contains(&tool.name.as_str()) {
                return Err(Error::Invalid(format!("reserved tool name: {}", tool.name)));
            }
            if !names.insert(tool.name.as_str()) {
                return Err(Error::Invalid(format!("duplicate tool name: {}", tool.name)));
            }
            if serde_json::from_str::<serde_json::Value>(&tool.input_schema).is_err() {
                return Err(Error::Invalid(format!(
                    "function tool `{}` input-schema is not valid JSON",
                    tool.name
                )));
            }
        }

        if self.messages.iter().all(|message| message.content.trim().is_empty()) {
            return Err(Error::Invalid("empty request".to_owned()));
        }

        if let Format::Schema(spec) = &self.format
            && serde_json::from_str::<serde_json::Value>(&spec.schema).is_err()
        {
            return Err(Error::Invalid("format schema is not valid JSON".to_owned()));
        }

        if let Some(worker) = self.grants.worker() {
            worker.validate().map_err(Error::Invalid)?;
        }

        Ok(())
    }
}

impl Grants {
    /// The directory lent to the completion, `None` where the guest lends none.
    #[must_use]
    pub fn location(&self) -> Option<&Location> {
        self.workspace.as_ref().map(|workspace| &workspace.location)
    }

    /// What the backend's worker may reach beyond the lent directory, `None`
    /// where the guest grants nothing more.
    #[must_use]
    pub fn worker(&self) -> Option<&WorkerGrant> {
        self.workspace.as_ref().and_then(|workspace| workspace.worker.as_ref())
    }
}

impl Effort {
    /// The level's name: `low`, `medium`, `high`, or the backend's own.
    #[must_use]
    pub const fn as_str(&self) -> &str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Other(level) => level.as_str(),
        }
    }
}

impl Generation {
    pub(crate) const fn is_set(&self) -> bool {
        self.temperature.is_some()
            || self.top_p.is_some()
            || self.max_tokens.is_some()
            || !self.stop_sequences.is_empty()
            || self.seed.is_some()
            || self.effort.is_some()
    }
}

impl WorkerGrant {
    // Holds each entry to its shape: an egress entry a host pattern, a read
    // root `~/` then a plain subpath, an environment variable a name. Fails
    // with the first entry that breaks its shape, as `invalid` detail.
    pub(crate) fn validate(&self) -> Result<(), String> {
        for entry in &self.egress {
            host_pattern(entry).map_err(|what| format!("worker egress `{entry}` {what}"))?;
        }
        for entry in &self.read {
            read_root(entry).map_err(|what| format!("worker read root `{entry}` {what}"))?;
        }
        for (name, _) in &self.env {
            if !is_env_name(name) {
                return Err(format!("worker env `{name}` is not an environment variable name"));
            }
        }
        Ok(())
    }
}

// `~/` then a plain subpath, as a workspace lend's is. Anything looser names
// the home (`~/.`) or, once a backend joins it, leaves it (`~//etc`)
fn read_root(entry: &str) -> Result<(), &'static str> {
    let Some(rest) = entry.strip_prefix("~/") else {
        return Err("must be spelled `~/<path>`");
    };
    if rest.split('/').all(|segment| segment.is_empty() || segment == ".") {
        return Err("names the home itself");
    }
    if rest.split('/').any(|segment| segment == "..") {
        return Err("holds `..`");
    }
    if !plain_subpath(rest) {
        return Err("is not a plain `/`-separated path");
    }
    Ok(())
}

fn is_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|first| first == b'_' || first.is_ascii_alphabetic())
        && bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
}

// the prompt: system text, each message (non-user ones under a `[role]`
// header) and the format's final-answer instruction, joined by blank lines
impl fmt::Display for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut blocks: Vec<String> = self.system.iter().cloned().collect();
        blocks.extend(self.messages.iter().map(|message| match message.role {
            Role::User => message.content.clone(),
            Role::System | Role::Assistant => {
                format!("[{}]\n{}", message.role, message.content)
            }
        }));
        blocks.push(self.format.instruction());
        f.write_str(&blocks.join("\n\n"))
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
        })
    }
}
