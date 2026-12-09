//! A FIFO-scripted `ModelClient` recording every request.

mod script;

use std::path::Path;
use std::sync::{Arc, Mutex};

use cap_std::ambient_authority;
use cap_std::fs::{Dir, MetadataExt as _};
use futures::FutureExt as _;
use omnia_wasi_model::{
    Answer, Budget, CommandRun, Exhausted, Format, FutureResult, Lend, Limits, ModelClient,
    Request, ToolHost, WorkerGrant,
};

use self::script::Script;
use crate::{Exchange, Seen, SeenFormat, SeenWorker};

// one step a scripted turn drives through the session before answering
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    Tool { name: String, arguments: String },
    Read { path: String },
    Write { path: String, bytes: Vec<u8> },
    // an empty path lists the root
    List { path: String },
}

#[derive(Clone, Debug)]
struct Completion {
    steps: Vec<Step>,
    // offered to the guest's `check` first when the request asks for one
    answer: Answer,
}

impl Completion {
    const fn answer(answer: Answer) -> Self {
        Self {
            steps: Vec::new(),
            answer,
        }
    }
}

/// A FIFO model backend recording every request and session exchange.
///
/// Answers are strings (or full [`Answer`]s) the `omnia:model` host hands to
/// the guest unvalidated, and a turn may drive declared tools and the
/// host-injected workspace tools through the session before answering. A
/// request with `check` set plays the backend's loop: each scripted turn is
/// one candidate offered to the guest's `check` and recorded; a rejection
/// advances to the next turn, and a script exhausted on a rejection is
/// `exhausted`, its detail the correction. A hard session failure —
/// undeclared tool, exhausted budget, closed results stream, a workspace op
/// without a grant — fails the completion the way a real backend's would. A
/// call past the script fails the completion the guest sees — a panic
/// inside a wasmtime host call would be worse — and records the overrun so
/// [`ScriptedModel::assert_exhausted`] still fails the test.
///
/// It observes its worker unless built [`unobserved`](Self::unobserved), and
/// reports the runs [`running`](Self::running) scripts per answer.
///
/// ```no_run
/// use omnia_test::host::{Backends, Deployment, ScriptedModel};
/// use omnia_wasi_model::WasiModel;
///
/// # async fn example(guest: &'static str) -> anyhow::Result<()> {
/// let model = ScriptedModel::answering(["42"]).calling(0, [("lookup", "{}")]);
/// let backends = Backends::defaults().await.model(model);
/// Deployment::new().guest("agent", guest).run_host::<WasiModel, _>(backends.clone()).await?;
/// assert_eq!(backends.model.exchanges()[0].tool, "lookup");
/// backends.model.assert_exhausted();
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct ScriptedModel {
    script: Script<Seen, Completion>,
    exchanges: Arc<Mutex<Vec<Exchange>>>,
    lent: Arc<Mutex<Vec<Option<Lent>>>>,
    limits: Limits,
    observes: bool,
}

impl ScriptedModel {
    /// A script of ordered answer strings.
    pub fn answering<S: Into<String>>(answers: impl IntoIterator<Item = S>) -> Self {
        Self::replying(answers.into_iter().map(|answer| Answer::from(answer.into())))
    }

    /// A script of ordered full answers — text, usage, and transcript.
    pub fn replying(answers: impl IntoIterator<Item = Answer>) -> Self {
        Self {
            script: Script::new(answers.into_iter().map(Completion::answer)),
            exchanges: Arc::new(Mutex::new(Vec::new())),
            lent: Arc::new(Mutex::new(Vec::new())),
            limits: Limits::default(),
            observes: true,
        }
    }

    /// Attaches `(tool, arguments)` calls to the turn at `index`; the
    /// backend drives them through the session before that turn answers.
    ///
    /// # Panics
    ///
    /// Panics when no turn is scripted at `index`.
    #[must_use]
    #[track_caller]
    pub fn calling<T: Into<String>, A: Into<String>>(
        self, index: usize, calls: impl IntoIterator<Item = (T, A)>,
    ) -> Self {
        let steps: Vec<Step> = calls
            .into_iter()
            .map(|(name, arguments)| Step::Tool {
                name: name.into(),
                arguments: arguments.into(),
            })
            .collect();
        self.stepping(index, steps)
    }

    /// Attaches a workspace `read` of `path` to the turn at `index`.
    ///
    /// # Panics
    ///
    /// Panics when no turn is scripted at `index`.
    #[must_use]
    #[track_caller]
    pub fn reading(self, index: usize, path: impl Into<String>) -> Self {
        self.stepping(index, [Step::Read { path: path.into() }])
    }

    /// Attaches a workspace `write` of `bytes` to `path` to the turn at
    /// `index`.
    ///
    /// # Panics
    ///
    /// Panics when no turn is scripted at `index`.
    #[must_use]
    #[track_caller]
    pub fn writing(self, index: usize, path: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        self.stepping(
            index,
            [Step::Write {
                path: path.into(),
                bytes: bytes.into(),
            }],
        )
    }

    /// Attaches a workspace `list` of `path` to the turn at `index`; the
    /// recorded outcome is the sorted entry names joined with `,`.
    ///
    /// # Panics
    ///
    /// Panics when no turn is scripted at `index`.
    #[must_use]
    #[track_caller]
    pub fn listing(self, index: usize, path: impl Into<String>) -> Self {
        self.stepping(index, [Step::List { path: path.into() }])
    }

    /// Attaches `runs` to the answer of the turn at `index`, the commands its
    /// worker reports it ran.
    ///
    /// # Panics
    ///
    /// Panics when no turn is scripted at `index`.
    #[must_use]
    #[track_caller]
    pub fn running(self, index: usize, runs: impl IntoIterator<Item = CommandRun>) -> Self {
        let runs: Vec<CommandRun> = runs.into_iter().collect();
        Self {
            script: self.script.edit(index, |turn| turn.answer.runs.extend(runs)),
            ..self
        }
    }

    /// Reports `limits` to the host in place of [`Limits::default`].
    #[must_use]
    pub const fn limited(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Reports to the host that it cannot observe its worker, so the host
    /// refuses every request that observes commands before the script is
    /// reached.
    #[must_use]
    pub const fn unobserved(mut self) -> Self {
        self.observes = false;
        self
    }

    /// Answers every completion past the scripted turns with `answer`
    /// instead of failing.
    ///
    /// # Panics
    ///
    /// Panics if a fallback was already set.
    #[must_use]
    pub fn then(self, answer: impl Fn() -> String + Send + Sync + 'static) -> Self {
        Self {
            script: self.script.then(move || Completion::answer(Answer::from(answer()))),
            ..self
        }
    }

    /// Every request in call order.
    #[must_use]
    pub fn seen(&self) -> Vec<Seen> {
        self.script.seen()
    }

    /// Every driven exchange in call order: declared tools under their own
    /// names, workspace operations under the host-injected `read`, `write`,
    /// and `list`, and each `check` round under `check` (candidate in,
    /// correction as the `Err` outcome).
    ///
    /// # Panics
    ///
    /// Panics if the exchange lock is poisoned.
    #[must_use]
    pub fn exchanges(&self) -> Vec<Exchange> {
        self.exchanges.lock().expect("exchanges lock").clone()
    }

    /// The workspace lent to each completion, in call order (`None` when
    /// nothing was lent or the lend was refused).
    ///
    /// Each is recorded once the completion's steps have run, so a lend the
    /// guest rearranged meanwhile is recorded as the backend then held it.
    ///
    /// # Panics
    ///
    /// Panics if the lend lock is poisoned.
    #[must_use]
    pub fn lent(&self) -> Vec<Option<Lent>> {
        self.lent.lock().expect("lent lock").clone()
    }

    /// Asserts that every scripted answer was consumed and no completion was
    /// requested past the script.
    ///
    /// # Panics
    ///
    /// Panics naming the number of unconsumed turns or overruns.
    #[track_caller]
    pub fn assert_exhausted(&self) {
        self.script.assert_exhausted();
    }

    #[track_caller]
    fn stepping(self, index: usize, steps: impl IntoIterator<Item = Step>) -> Self {
        let steps: Vec<Step> = steps.into_iter().collect();
        Self {
            script: self.script.edit(index, |turn| turn.steps.extend(steps)),
            ..self
        }
    }
}

impl ScriptedModel {
    async fn answer(
        &self, request: &Request, tool_host: &Arc<dyn ToolHost>,
    ) -> anyhow::Result<Answer> {
        loop {
            let turn = self.turn(request)?;
            self.drive(tool_host, turn.steps).await?;
            if !request.check {
                return Ok(turn.answer);
            }

            let outcome = tool_host.check(turn.answer.answer.clone()).await?;
            self.exchanges.lock().expect("exchanges lock").push(Exchange {
                tool: CHECK_TOOL.to_owned(),
                arguments: turn.answer.answer.clone(),
                outcome: outcome.clone().map(|()| String::new()),
            });
            match outcome {
                Ok(()) => return Ok(turn.answer),
                // the next scripted answer is the corrected attempt; none left is
                // the budget, typed so the host surfaces `exhausted`
                Err(correction) if self.script.remaining() == 0 => {
                    return Err(Exhausted::new(Budget::Responses, correction).into());
                }
                Err(_) => {}
            }
        }
    }

    // A guest completing past the script sees a backend failure, not a host
    // panic inside the wasmtime call; `try_next` records the overrun.
    fn turn(&self, request: &Request) -> anyhow::Result<Completion> {
        self.script.try_next(Seen::from(request)).ok_or_else(|| {
            let consumed = self.script.seen().len();
            anyhow::anyhow!(
                "model script exhausted: {} turn(s) consumed, none scripted for request \
                 #{consumed}",
                consumed - 1
            )
        })
    }

    async fn drive(&self, tool_host: &Arc<dyn ToolHost>, steps: Vec<Step>) -> anyhow::Result<()> {
        for step in steps {
            let exchange = match step {
                Step::Tool { name, arguments } => Exchange {
                    outcome: tool_host.call_tool(name.clone(), arguments.clone()).await?,
                    tool: name,
                    arguments,
                },
                Step::Read { path } => {
                    let bytes = tool_host.read(path.clone()).await?;
                    Exchange {
                        tool: "read".to_owned(),
                        arguments: path,
                        outcome: Ok(String::from_utf8_lossy(&bytes).into_owned()),
                    }
                }
                Step::Write { path, bytes } => {
                    tool_host.write(path.clone(), bytes).await?;
                    Exchange {
                        tool: "write".to_owned(),
                        arguments: path,
                        outcome: Ok(String::new()),
                    }
                }
                Step::List { path } => {
                    let mut names: Vec<String> = tool_host
                        .list(path.clone())
                        .await?
                        .into_iter()
                        .map(|entry| entry.name)
                        .collect();
                    names.sort();
                    Exchange {
                        tool: "list".to_owned(),
                        arguments: path,
                        outcome: Ok(names.join(",")),
                    }
                }
            };
            self.exchanges.lock().expect("exchanges lock").push(exchange);
        }
        Ok(())
    }
}

impl Default for ScriptedModel {
    fn default() -> Self {
        Self::replying([])
    }
}

impl ModelClient for ScriptedModel {
    fn complete(&self, request: Request, tool_host: Arc<dyn ToolHost>) -> FutureResult<Answer> {
        let this = self.clone();
        async move {
            let answered = this.answer(&request, &tool_host).await;
            let lent = tool_host.lend().map(Lent::of).transpose()?;
            this.lent.lock().expect("lent lock").push(lent);
            answered
        }
        .boxed()
    }

    fn limits(&self) -> Limits {
        self.limits
    }

    fn observes_worker(&self) -> bool {
        self.observes
    }
}

/// The workspace lent to one completion, as its backend held it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lent {
    /// The lent directory's `(device, inode)`, which no rename or link
    /// beneath the mount changes.
    pub identity: (u64, u64),
    /// Whether the lend lies beneath a writable mount.
    pub writable: bool,
}

impl Lent {
    /// The lend a test expects of the directory at `path`.
    ///
    /// # Panics
    ///
    /// Panics when no directory at `path` can be opened.
    #[must_use]
    #[track_caller]
    pub fn at(path: impl AsRef<Path>, writable: bool) -> Self {
        let path = path.as_ref();
        let identity = Dir::open_ambient_dir(path, ambient_authority())
            .and_then(|dir| identity(&dir))
            .unwrap_or_else(|err| panic!("reading the directory at {}: {err}", path.display()));
        Self { identity, writable }
    }

    fn of(lend: &Lend) -> anyhow::Result<Self> {
        let identity = identity(lend.dir())
            .map_err(|err| anyhow::anyhow!("reading the lent directory: {err}"))?;
        Ok(Self {
            identity,
            writable: lend.writable(),
        })
    }
}

fn identity(dir: &Dir) -> std::io::Result<(u64, u64)> {
    let meta = dir.dir_metadata()?;
    Ok((meta.dev(), meta.ino()))
}

const CHECK_TOOL: &str = "check";

impl From<&Request> for Seen {
    fn from(request: &Request) -> Self {
        Self {
            system: request.system.clone(),
            messages: request.messages.iter().map(|message| message.content.clone()).collect(),
            format: match &request.format {
                Format::Text => SeenFormat::Text,
                Format::Json => SeenFormat::Json,
                Format::Schema(schema) => SeenFormat::Schema {
                    name: schema.name.clone(),
                    schema: schema.schema.clone(),
                },
            },
            tools: request.tools.iter().map(|tool| tool.name.clone()).collect(),
            temperature: request.generation.as_ref().and_then(|generation| generation.temperature),
            effort: request
                .generation
                .as_ref()
                .and_then(|generation| generation.effort.as_ref())
                .map(|effort| effort.as_str().to_owned()),
            // the descriptor cannot cross into a plain record; the subpath is what the guest chose
            workspace: request.grants.location().map(|location| location.subpath.clone()),
            worker: request.grants.worker().map(SeenWorker::from),
            check: request.check,
            observe: request.observe,
        }
    }
}

impl From<&WorkerGrant> for SeenWorker {
    fn from(grant: &WorkerGrant) -> Self {
        Self {
            egress: grant.egress.clone(),
            read: grant.read.clone(),
            env: grant.env.clone(),
        }
    }
}
