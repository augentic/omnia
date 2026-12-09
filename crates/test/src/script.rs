//! The records a scripted model keeps of each request and tool call.

/// One model request a scripted model recorded, field for field.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    /// The system prompt.
    pub system: Option<String>,
    /// Message bodies in turn order.
    pub messages: Vec<String>,
    /// The requested output shape.
    pub format: SeenFormat,
    /// Declared function tool names, in declaration order.
    pub tools: Vec<String>,
    /// The sampling temperature, when the request set one.
    pub temperature: Option<f32>,
    /// The reasoning effort, by the level's name, when the request set one.
    pub effort: Option<String>,
    /// The workspace lent to the model, if any.
    pub workspace: Option<String>,
    /// What the request granted the backend's worker beyond the lend, if
    /// anything.
    pub worker: Option<SeenWorker>,
    /// Whether the request asked the guest to `check` each candidate.
    pub check: bool,
    /// Whether the request asked for the commands the backend's worker ran.
    pub observe: bool,
}

// The temperature is a sampling control copied from the request; NaN is
// never a meaningful setting, so total equality holds.
impl Eq for Seen {}

/// The worker grant a recorded request carried, field for field.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SeenWorker {
    /// The hosts the worker may reach through the backend's egress proxy.
    pub egress: Vec<String>,
    /// The `~/` roots the worker may read.
    pub read: Vec<String>,
    /// The variables set for the worker.
    pub env: Vec<(String, String)>,
}

/// The output shape a recorded request asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SeenFormat {
    /// Plain text.
    #[default]
    Text,
    /// A JSON object.
    Json,
    /// JSON constrained by a named schema.
    Schema {
        /// The schema name passed to the provider.
        name: String,
        /// The JSON Schema document.
        schema: String,
    },
}

/// One tool call a scripted model drove, and the outcome the code under test
/// answered with.
///
/// A `check` round is recorded under the reserved name `check`, with the
/// candidate as `arguments` and the correction as the `Err` outcome. A
/// workspace operation is recorded under the host-injected tool name `read`,
/// `write`, or `list`, with the path as `arguments`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exchange {
    /// Tool name.
    pub tool: String,
    /// JSON arguments as sent.
    pub arguments: String,
    /// The answer; `Err` is the tool's model-visible failure text.
    pub outcome: Result<String, String>,
}
