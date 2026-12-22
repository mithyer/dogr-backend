//! `terminal.resume_args`: single arguments of the resume command a program reported (OSC 7577). The core does not know
//! what they mean; a client that knows the program names the ones it needs, so the whole command never leaves the core.

use super::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct ResumeArgsParams {
    /// The terminal: `t7`, a name, or `machine/t7`.
    pub terminal: String,
    /// The arguments to look up, as the program writes them (`--session`).
    #[serde(default)]
    pub names: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct ResumeArgsResult {
    /// Null while no program in this terminal has a resume command: it never reported one, took it back, or ended.
    pub resume: Option<ResumeArgs>,
}

/// What a client may know of a resume command: its program, its folder, and the values it asked for by name.
#[derive(Serialize, JsonSchema, Debug, PartialEq)]
pub struct ResumeArgs {
    /// The program the command starts, as reported: a name or an absolute path.
    pub program: String,
    /// The folder the command runs in; null if neither the report nor the process told it.
    pub cwd: Option<String>,
    /// The value of each asked name the command has: the argument after it, or what follows `name=`. The first one counts.
    pub values: BTreeMap<String, String>,
}

pub(super) async fn terminal_resume_args(core: Ctx<'_>, p: ResumeArgsParams) -> Result<ResumeArgsResult, RpcError> {
    let id = resolve(core, &p.terminal)?;
    let st = core.lock();
    let resume = st.reg.terminals.get(&id).filter(|t| t.is_live()).and_then(|t| t.resume.as_ref()?.args(&p.names));
    Ok(ResumeArgsResult { resume })
}
