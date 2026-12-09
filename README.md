<p align="center"><img src="assets/dispatch-logo.svg" width="96" alt="Dispatch"></p>

# Dispatch

**Keep autonomous software work valid while the code moves.**

**Dispatch 0.6.0 — experimental developer preview**

<p align="center"><a href="https://rundispatch.sh/#explainer"><img src="https://rundispatch.sh/media/how-dispatch-works-short.gif" width="720" alt="How Dispatch works, in 30 seconds: two agents start from the same code; Dispatch sees where their changes touch and tells the live agent in a note; once one lands, the other is asked once to catch up, merges the commit it names, and its S0 follows, so its own change is judged again and dispatch accept applies it."></a></p>
<p align="center"><sub>30 seconds, no sound. The full video and its transcript are at <a href="https://rundispatch.sh/docs/concepts#transcript">rundispatch.sh/docs/concepts</a>.</sub></p>

A coding agent works from a snapshot of your source while the real source keeps
changing: you edit files, another result is accepted, a teammate merges. Dispatch
keeps the snapshot the work began from (S0) and the patch it produced (Δ), and
before anything lands it checks whether the work still holds against the source as
it is now. The answer is a verdict with reasons, not a merge conflict:
**CONTINUE**, **REFRESH** or **STOP**. A stale result is never applied.

Everything Dispatch does is local. Provider execution requires the provider’s
service; Dispatch itself needs no account, no network service and no upload.

- **Your agents, as they are.** In a watched project, a Claude Code or Hermes session
  in its own worktree becomes Work by itself, and so does a Claude Code subagent in its
  own worktree. Codex and Cursor Agent worktrees are found too, and any other agent
  works through `dispatch attach -- <agent>`. [Attach and watching →](docs/attach.md)
- **Nothing lands unless it still holds.** A result lands only while its patch still
  applies to the source as it is now. When the source moved, `dispatch accept` runs
  your checks on the merged result first. A REFRESH or STOP is refused, and the source
  is left unchanged. When several results are ready in a Git project, `dispatch
  accept` proposes landing them together, a change before what uses it, behind one
  approval and one run of your checks. [Review and accept →](docs/product-guide.md#decisions-and-review)
- **A verdict with reasons.** Every verdict says why: for example, the patch no longer
  applies to a file, the change is already in the source, or your checks failed on the
  merged result. Dispatch also derives the facts the work relied on, declaration by
  declaration for Rust and Python and file by file elsewhere. They tell live agents
  when other Work touches theirs, order results that land together, and can hold back
  a result whose patch still applies. [Coherence →](docs/coherence.md)
- **Checks you allow run by themselves.** Your consent names the exact commands. When
  a Claude Code or Hermes session ends, Dispatch freezes its change and runs them, and
  that finish never applies anything. A tree that passed is not checked again.
- **It shows what needs you.** While a project is watched, every Work's verdict stays
  current as the code moves. `dispatch watch` shows them, lists Claude Code sessions
  waiting for a permission or your next prompt first, and says, as advice, where two
  pieces of Work already touch.
- **Live agents hear of each other.** A Claude Code or Hermes 0.18.2 session in a watched
  project (not Hermes 0.23.2's, whose hooks run in its gateway) gets a short note through
  its hooks when other Work changes the same declaration, one it uses, or the same lines,
  and when such Work lands, naming the recorded commit that holds it. A note is
  information and asks nothing. When a landing changes or removes a declaration the
  agent's Work relies on, Dispatch asks the agent once, through the same hooks, to merge
  it. When the agent merges that commit, its S0 follows, with proof, so its Δ is its own
  change again.
  [Notes and catch-up →](docs/attach.md#notes-to-live-agents)
- **Your orchestrator, connected.** When one coding agent hands parts of a task to
  others, it can do that through `dispatch mcp`, Dispatch's local MCP server, from
  Claude Code, Codex or Cursor. It sees every Work and what waits on you, waits for a
  finish instead of polling, launches the agents you allowed in this project, tells a
  live Claude Code worker something verbatim, and gets what can land with the exact
  `dispatch accept` command for you to type. No tool lands anything.
  [Orchestrating agents →](docs/orchestrating.md)

## Install

```sh
curl -fsSL https://rundispatch.sh/install | sh
```

It installs `dispatch` into `~/.local/bin` for macOS (Apple silicon or Intel) or Linux
(x86_64 or aarch64), checked against the release's `SHA256SUMS`. That address redirects
to `https://github.com/rundispatch/dispatch/releases/latest/download/install.sh`. Manual
download, upgrades and uninstalling: [install, upgrade, uninstall](docs/release-install.md).

## Quick start

```sh
cd your-project
dispatch setup       # on a terminal: checks, consent, hooks, watching
claude --worktree    # work: your agent in its own worktree, or dispatch attach -- <agent>
dispatch accept      # once the result is ready for review
```

`dispatch setup` is one pass, and each step can be skipped. To let Dispatch launch the
agent instead, `dispatch run "<task>"` runs it from a frozen snapshot in a workspace of
its own. [Quick start →](https://rundispatch.sh/docs/quick-start)

## Safety

> **Local execution is not a security sandbox.**

Agents and project checks run with your user's permissions. Dispatch tracks an agent
only in a workspace of its own, never in your checkout, and applies only a result that
still holds against your source. [Safety and source behavior →](docs/reference.md#safety-and-source-behavior)

## Docs

- [rundispatch.sh/docs](https://rundispatch.sh/docs): quick start, concepts, guides,
  commands, configuration and verdicts.
- In this repository, versioned with the code:
  - [reference](docs/reference.md): commands, configuration and current boundaries;
  - [attach and watching](docs/attach.md): sessions, worktrees, hooks and the
    background owner;
  - [coherence](docs/coherence.md): facts, verdicts, merged checks and the fixture
    matrix;
  - [product guide](docs/product-guide.md): setup, checks, review and auto-apply;
  - [orchestrating agents](docs/orchestrating.md): `dispatch mcp`, for a coding agent
    that orchestrates others;
  - [install, upgrade, uninstall](docs/release-install.md);
  - [coherence validation](docs/coherence-validation.md): what is claimed and measured,
    and what would show it wrong;
  - [building Dispatch with Dispatch](docs/self-hosting.md).

## For coding agents

Read [AGENTS.md](AGENTS.md) before changing this repository. To operate Dispatch for
someone, see the [agent guide](https://rundispatch.sh/docs/agents).

## Development

```bash
cargo fmt --check
cargo test
cargo clippy --all-targets -- -D warnings
```

The tests need only Rust, `git`, `python3` and `sh`. `scripts/test-in-docker.sh` runs
them in CI's Linux image, and with `DISPATCH_DOCKER_STRESS=1` on a loaded machine, as CI
does on every pull request. [Testing and CI →](docs/reference.md#testing-and-ci)

## License

[MIT](LICENSE).
