# Governed Computer Use and Browser Use

Claude's computer use toolset (`computer_toolset_20260801`) and browser use toolset
(`browser_toolset_20260801`) let a model click, type, scroll and read pages in an environment
your application runs. ADK-Rust runs each action the model asks for as an ordinary tool call, so
every action passes through the governed tool path before anything acts:

| Control | Applies to each action |
|---------|------------------------|
| Tool policy (`DeclarativePolicy`, `ToolPolicy`) | Allow, deny, or require approval per member (`computer.left_click`, `browser.navigate`), with argument predicates such as `DomainIn` on `/url` |
| Confirmations and standing approvals | A held action waits for a person or a recorded decision, bound to its exact arguments |
| Kill switch | `runner.governance().freeze(reason)` refuses every later action |
| Run budget | Each action counts as a tool call; a batch that does not fit runs nothing |
| Action ledger and audit trail | Each action is ledgered and its decision recorded, the skipped ones included |
| Egress policy | `browser.navigate` declares its destination; observations declare none |

Nothing a model decides overrides a deny: a refused, failed or held action stops the rest of the
model's turn. Claude often sends a batch — click a field, type, press Enter — in one turn, and
the later actions assume the earlier ones succeeded. The members share one ordered batch
(`Tool::batch_group`), so `LlmAgent` runs them in order, one at a time, and answers every action
after the first that does not complete with the halt text (`Not executed: an earlier computer
action in this turn failed.`) instead of running it. A denied click never leads to typing into
whatever field had focus.

## Browser use over WebDriver

`adk_browser::BrowserUseToolset` implements the browser use members over a WebDriver session
(ChromeDriver, geckodriver, Selenium). It offers the toolset's 27 default members;
`javascript_exec` and `file_upload` are offered only when enabled, and `read_console` and
`read_network`, which WebDriver cannot capture, are never offered.

```rust
use std::sync::Arc;

use adk_agent::LlmAgentBuilder;
use adk_browser::{BrowserConfig, BrowserSession, BrowserUseToolset};
use adk_core::{DeclarativePolicy, RunConfig};
use adk_model::anthropic::{AnthropicClient, AnthropicConfig};

fn build() -> Result<(adk_agent::LlmAgent, RunConfig), Box<dyn std::error::Error>> {
    let browser = Arc::new(BrowserSession::new(
        BrowserConfig::new().headless(true).viewport(1280, 800),
    ));
    let model = AnthropicClient::new(AnthropicConfig::new(
        std::env::var("ANTHROPIC_API_KEY")?,
        "claude-sonnet-5-5",
    ))?;
    let agent = LlmAgentBuilder::new("researcher")
        .instruction("Answer from the pages you open. Read the page before you click.")
        .model(Arc::new(model))
        .toolset(Arc::new(BrowserUseToolset::new(browser)))
        .build()?;
    // Reading is free; opening a site outside the allowlist, and typing, need a person.
    let policy = DeclarativePolicy::builder()
        .allow("browser.read_page")
        .allow("browser.get_page_text")
        .allow("browser.screenshot")
        .require_approval("browser.type", "typing needs a person")
        .allow("browser.*")
        .build();
    Ok((agent, RunConfig::builder().tool_policy(Arc::new(policy)).build()))
}
```

| Member | How it runs |
|--------|-------------|
| `navigate` | `http` and `https` only; loopback, private, link-local and metadata addresses refused, also after redirects (`with_private_network_access` to allow them); `back`, `forward`, `reload` |
| `read_page`, `find` | An accessibility-style tree from the rendered page; each element gets a reference (`[ref_2]`) a later click, `form_input` or `scroll_to` targets; a stale reference is an error asking for a fresh read |
| `get_page_text` | The visible text of `main`, `article` or the body, up to 50,000 characters |
| Pointer members | A target is a viewport coordinate in screenshot pixels or a reference, scrolled into view first; WebDriver actions perform the click |
| `screenshot`, `zoom` | PNG of the viewport, resized when needed to fit Claude's image limits (2,576 px long edge, 4,784 visual tokens); `zoom` crops and scales a region |
| Tab members | Results carry the `browser_state` block; a click that opens a tab reports `tab_opened` |

## Computer use over an actuator

`adk_computer_use::ComputerUseToolset` implements the computer use members over an
`adk_core::ComputerActuator`, the trait an environment implements to perform a
`ComputerAction` (click, drag, scroll, type, key, screenshot, zoom). The toolset offers only the
members the actuator supports, bounds coordinates by the display, and returns screenshots as
images. Every action passes through the governed path, and an application hands the actuator
over explicitly.

| Actuator | Environment |
|----------|-------------|
| `adk_browser::WebDriverComputer` | A browser viewport as the display, over WebDriver; every action but the ones added in 3.1, `zoom` included |
| `adk_computer_use::McpComputerActuator` | A desktop, through a running `computer-use-mcp` server's plain tools; see [A desktop through computer-use-mcp](#a-desktop-through-computer-use-mcp) |
| `adk_vision::screen::FittedActuator` | Wraps any actuator: screenshots resized to the model's image limits with the scale kept, every point (clicks, drags, paths, moves, point targets) and `zoom` region scaled back, `zoom` cropped from a full-resolution capture when the inner actuator has none ([Screen Grounding](../vision/screen.md#claudes-computer-use-toolset)) |
| Your own `ComputerActuator` | A virtual desktop, a remote desktop session, or a device |

```rust
use std::sync::Arc;

use adk_agent::LlmAgentBuilder;
use adk_browser::{BrowserConfig, BrowserSession, WebDriverComputer};
use adk_computer_use::{ComputerUseMember, ComputerUseToolset};
use adk_core::Llm;

fn build(model: Arc<dyn Llm>) -> Result<adk_agent::LlmAgent, adk_core::AdkError> {
    let browser = Arc::new(BrowserSession::new(BrowserConfig::new().viewport(1280, 800)));
    let computer = ComputerUseToolset::new(Arc::new(WebDriverComputer::new(browser)))
        .without(ComputerUseMember::HoldKey);
    LlmAgentBuilder::new("operator").model(model).toolset(Arc::new(computer)).build()
}
```

The model adapter declares the members as one toolset entry offering exactly the members the
agent has, at the version the model accepts: `computer_toolset_20260801` for Claude Sonnet 5.5,
Opus 5.5, Haiku 5.5 and Fable 5.2, and `computer_20251124` with the display size for Claude
Opus 4.7. See [Anthropic: Computer Use and Browser Use](../models/anthropic.md#computer-use-and-browser-use).

### A desktop through computer-use-mcp

`McpComputerActuator` performs each action with one of the server's plain tools.
`McpComputerActuator::builder(toolset).connect()` lists the server's tools and takes one
screenshot, which fixes the display size the toolset declares.

| Action | Server tool | Profile |
|--------|-------------|---------|
| Screenshot | `screenshot` of the whole display, as a PNG at `screenshot_width` pixels (1,280 by default) | every profile |
| Click, move, scroll, type, key, hold key, cursor position | `click`, `mouse_move`, `scroll`, `type`, `key`, `hold_key`, `cursor_position` | `core` and above |
| Drag, mouse down, mouse up | `mouse_drag` or `left_click_drag`, `left_mouse_down`, `left_mouse_up` | `ax` and above (`COMPUTER_USE_PROFILE=ax`) |
| Drag along a path, move with modifiers held | `mouse_drag` with `path` (2 to 64 points), `mouse_move` with `modifiers` | `ax` and above; `core` and above |
| Click an element | `click` with the `ref` an `observe` call returned; offered where the server lists `observe` (8.0 and later) | where listed |
| Click a text | `click_text` with `match: exact`, the left or right button | where listed |
| Zoom | None: the server returns the region unscaled, and the toolset withholds `zoom` | — |
| Side buttons, scrolling by pixels | None: no plain tool performs them | — |

The model works in screenshot pixels, and the server takes logical screen points. Each screenshot
reply states its mapping (`screen_x = 0 + image_x * 2.0000`), and the actuator converts every
coordinate with the latest one. An action whose tool the server's profile does not list is
withheld from the model. The server's own guards still apply: input from the person, Pause or
Stop on its status card, and its policy refuse an action, and the refusal reaches the model as the
tool's error.

```rust
use std::sync::Arc;

use adk_agent::LlmAgentBuilder;
use adk_computer_use::{ComputerUseToolset, McpComputerActuator};
use adk_core::Llm;
use adk_tool::McpToolset;
use adk_tool::mcp::rmcp::{ServiceExt, transport::TokioChildProcess};
use tokio::process::Command;

async fn build(model: Arc<dyn Llm>) -> Result<adk_agent::LlmAgent, Box<dyn std::error::Error>> {
    let mut command = Command::new("npx");
    command.args(["-y", "@zavora-ai/computer-use-mcp"]).env("COMPUTER_USE_PROFILE", "ax");
    let server = Arc::new(McpToolset::new(().serve(TokioChildProcess::new(command)?).await?));

    let actuator = McpComputerActuator::builder(server).screenshot_width(1280).connect().await?;
    let computer = ComputerUseToolset::new(Arc::new(actuator));
    Ok(LlmAgentBuilder::new("operator").model(model).toolset(Arc::new(computer)).build()?)
}
```

> **Note:** `ComputerUseMcpRuntime`, which drives the [reference graph](index.md), calls governed
> tools (`preview_action`, `execute_action`, control leases, target reservations,
> `emergency_stop`) that no released `computer-use-mcp` serves. Use `McpComputerActuator` to act
> through the server.

### Paths, targets and batches

`ComputerAction` has five more actions, and `ComputerActuator` two more methods. The default
`supports` returns `false` for the new kinds, so an actuator offers one only once it performs it.

| Action or method | Does | `McpComputerActuator` | `WebDriverComputer` |
|------------------|------|-----------------------|---------------------|
| `DragPath { path, modifiers }` | Presses at the first point, moves through each, releases at the last | `mouse_drag` | Not offered |
| `MoveWith { at, modifiers }` | Moves the cursor with modifier keys held | `mouse_move` | Not offered |
| `ClickTarget { target, button, count }` | Clicks a `ScreenTarget`: an accessibility `Element { reference }`, a `Text { label }`, or a `Point` | `click` with `ref` or `coordinate`, `click_text` | Not offered |
| `ScrollBy { at, dx, dy, modifiers }` | Scrolls by pixels | Not offered | Not offered |
| `ExtraButton { button, at }` | Presses the back or forward side button | Not offered | Not offered |
| `supports_target(&ScreenTarget)` | Whether the actuator can click that target; by default a `Point` only | `observe` and `click` for an element, `click_text` for a text | — |
| `perform_batch(actions)` | Performs in order and stops at the first failure; returns a `BatchActuation` with the outputs before it and the failure | The default | The default |

An element or a text is found again when the action runs, so a click lands where the control is
now, and a reference that no longer matches is refused instead of clicked. Prefer an
accessibility target to a pixel wherever `supports_target` allows it.
`adk_vision::screen::FittedActuator` scales the points of the new actions back to the full
screenshot and passes element and text targets through unchanged.

The `conformance` feature of `adk-core` has a suite for actuators over a test environment:
implement `ComputerActuatorHarness` and call `computer_actuator_conformance_tests!`.

| Case | Contract |
|------|----------|
| Unsupported actions are refused | An action of a kind the actuator does not support, or a click on a target it does not resolve, fails and reaches nothing |
| A batch stops at its first failure | `perform_batch` stops at a click with an unknown modifier, reports the output before it, and performs nothing after it |
| Screenshots match the display size | A screenshot is as large as `display_size` says |

```rust
use std::sync::{Arc, Mutex};

use adk_core::conformance::ComputerActuatorHarness;
use adk_core::{
    ActuationOutput, AdkError, ComputerAction, ComputerActionKind, ComputerActuator, Result,
    async_trait,
};

/// Types into a test field and refuses every other action.
#[derive(Default)]
struct Keyboard(Mutex<Vec<String>>);

#[async_trait]
impl ComputerActuator for Keyboard {
    fn display_size(&self) -> Option<(u32, u32)> {
        None
    }

    fn supports(&self, kind: ComputerActionKind) -> bool {
        kind == ComputerActionKind::Type
    }

    async fn perform(&self, action: ComputerAction) -> Result<ActuationOutput> {
        match action {
            ComputerAction::Type { text } => {
                self.0.lock().unwrap().push(text);
                Ok(ActuationOutput::Done)
            }
            other => Err(AdkError::tool(format!("cannot perform {:?}", other.kind()))),
        }
    }
}

struct Harness(Arc<Keyboard>);

#[async_trait]
impl ComputerActuatorHarness for Harness {
    async fn open(&self) -> Arc<dyn ComputerActuator> {
        self.0.clone()
    }

    async fn effects(&self) -> usize {
        self.0.0.lock().unwrap().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    adk_core::computer_actuator_conformance_tests! {
        harness = Harness(Arc::new(Keyboard::default())),
    }
}
```

The cases act at the centre of the display, so run them against a test environment, never a
person's desktop.

> **Note:** `ComputerUseToolset` offers no member for the new actions yet, so a model cannot ask
> for them through it.

### OpenAI's computer tool

OpenAI's GA `computer` tool sends a `computer_call` with a batch of `actions` and, at times,
`pending_safety_checks`. With the `openai-computer` feature of `adk-computer-use`,
`OpenAIComputerTool` is a toolset: the `computer` tool, which declares `{"type": "computer"}`,
one member tool per kind of action, and `computer.capture_screen`. The OpenAI Responses client
expands each completed `computer_call` `C` into one function call per action
([Client-Executed Calls](../models/openai-responses.md#client-executed-calls)), so the agent puts
every action through its own governed path, as it does each member call of Claude's toolset:

| Call ID | Tool | Does |
|---------|------|------|
| `C` | `computer` | Acknowledges the pending safety checks once a person approves them |
| `C/0`, `C/1`, ... | The member for each action, below | Performs the action once the governed path authorizes it |
| `C/screen` | `computer.capture_screen` | Captures the screen, also after the batch stopped |

1. **Safety checks.** A `computer` call with pending safety checks declares that it needs a
   confirmation decision (`Tool::requires_confirmation`), so the agent's governed path decides
   it as it decides a tool named in `require_tool_confirmation`: a decision keyed by its call
   ID, a `tool_approvals` entry, the approval store or the confirmation handler; no reviewer or
   standing grant answers it, and a tool policy can still deny it. With no decision the call is
   held: the batch stops, the run ends, as any held call does, and the next run resumes the call
   once a decision is recorded. The checks are acknowledged only when a person decided
   (`ConfirmationSource::is_person`, which the tool reads from
   `ToolContext::confirmation_source`):

   | Decision | Acknowledges the checks |
   |----------|-------------------------|
   | Keyed by the call's ID (`tool_confirmation_decisions`) | Yes |
   | Recorded in the approval store | Yes |
   | A confirmation handler that declares `asks_a_person` | Yes |
   | Any other confirmation handler | No |
   | A `tool_approvals` entry | No |

   A decision that does not acknowledge them fails the `computer` call, which stops the batch.
   A refusal does the same.
2. **Each action, in order.** Each action is its own call, governed as any tool call: tool
   policy, confirmations, the decision gate, guardrails, budgets, the kill switch before each
   call, the resource lane and the action ledger, which records each action's call, verdict and
   outcome. The calls share the `computer` batch: the first action that is refused, held or fails
   stops the rest, which are answered with the halt text and never reach the actuator. A held
   action ends the run, as any held call does, and the next run resumes it once a person
   decides.
3. **Answer.** `computer.capture_screen` runs after the batch, whatever became of it. The
   Responses client folds the answers into one `computer_call_output`: the latest screenshot
   among them, and `acknowledged_safety_checks` when a person approved them.

| Action | Member | Performed as |
|--------|--------|--------------|
| `click` (`left`, `right`, `wheel`) | `computer.left_click`, `computer.right_click`, `computer.middle_click` | `ClickTarget` on the resolved element; else `Click` at the pixel |
| `click` (`back`, `forward`) | `computer.back_click`, `computer.forward_click` | `ExtraButton` |
| `double_click` | `computer.double_click` | As `click`, twice |
| `drag` | `computer.left_click_drag` | `DragPath`; `Drag` for two points when the actuator has no `DragPath` |
| `move` | `computer.mouse_move` | `MoveTo`; `MoveWith` with modifier keys |
| `scroll` | `computer.scroll` | `ScrollBy` by `scroll_x`, `scroll_y` |
| `keypress` | `computer.key` | `Key`, the keys joined with `+` (`CTRL`, `ENTER` → `ctrl+Return`) |
| `type` | `computer.type` | `Type` |
| `wait` | `computer.wait` | Two seconds, as OpenAI's samples wait |
| `screenshot` | `computer.screenshot` | `Screenshot` |
| Any other | `computer.unsupported_action` | Nothing |

The member names are the ones Claude's toolset uses, so one tool policy governs both providers.
Allow `computer` and `computer.capture_screen` as well. An action that cannot be performed — an
unknown type, a coordinate off the display, or a kind the actuator does not perform, such as
`scroll` and the side buttons on `McpComputerActuator` — is returned unmade before any policy or
person sees it, and stops the batch.

OpenAI's actions name pixels only. `with_element_resolver` takes an `ElementResolver` that finds
the accessibility element at a pixel of the screen the model planned on; a click without
modifier keys then goes to that element by reference wherever `supports_target` allows it, so it
lands on the control even if it moved, and a reference that no longer matches is refused.

```rust
use std::sync::Arc;

use adk_agent::{LlmAgent, LlmAgentBuilder};
use adk_computer_use::{ElementResolver, OpenAIComputerTool};
use adk_core::{AdkError, ComputerActuator, Result, ScreenPoint};
use adk_model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig};
use async_trait::async_trait;

/// The elements of the last accessibility snapshot: reference and `[x0, y0, x1, y1]` bounds.
struct Snapshot(Vec<(String, [i64; 4])>);

#[async_trait]
impl ElementResolver for Snapshot {
    async fn element_at(&self, at: ScreenPoint) -> Result<Option<String>> {
        Ok(self
            .0
            .iter()
            .find(|(_, [x0, y0, x1, y1])| (*x0..*x1).contains(&at.x) && (*y0..*y1).contains(&at.y))
            .map(|(reference, _)| reference.clone()))
    }
}

fn operator(
    api_key: &str,
    desktop: Arc<dyn ComputerActuator>,
    snapshot: Snapshot,
) -> std::result::Result<LlmAgent, AdkError> {
    let model = OpenAIResponsesClient::new(OpenAIResponsesConfig::new(api_key, "gpt-6.2-sol"))?;
    let computer = OpenAIComputerTool::new(desktop).with_element_resolver(Arc::new(snapshot));
    LlmAgentBuilder::new("operator").model(Arc::new(model)).toolset(Arc::new(computer)).build()
}
```

> **Note:** `computer_call_output` carries only the screenshot and the acknowledged checks, so
> the model reads a halted batch from the screen; each action's outcome stays in the session's
> function responses and the action ledger. When no answer of a call carries a screenshot — the
> kill switch also refused the capture — the call is answered with the screenshot of the
> previous computer call. Several `computer_call`s in one response run as separate batches.

### Resource lanes

Every member that touches the desktop, of both toolsets, takes the `desktop` resource lane
(`COMPUTER_LANE`), so two sessions driving one desktop act one at a time, with a `Queued` event
while a call waits. A pause (`computer.wait`) takes none. `with_resource_lane` names another
lane, one per desktop when a process drives several; `without_resource_lane` takes none. A lane
is held for one call, so the calls of two sessions' batches can still alternate.

## Security

Run the browser or desktop in a dedicated container or virtual machine with a fresh profile that
holds no credentials. Everything a page shows is untrusted input that can try to redirect the
model. The governed path decides what runs; isolation limits what a mistake can reach.

- Require approval for actions that buy, send, post or change accounts.
- Leave `javascript_exec` and `file_upload` off unless the task needs them; `file_upload` reads
  only under the directories `with_file_upload` names.
- With a run egress policy, `browser.navigate` is checked against it. Other acting members
  declare their network use as undeclared, which such a policy refuses, unless
  `with_egress(ToolEgress::Enforced)` says the environment's traffic goes through a proxy that
  enforces the policy.

### Remaining work

- `ComputerUseMcpRuntime` calls governed tools no released `computer-use-mcp` serves. Whether it
  becomes an adapter over the plain tools or is retired waits on the server's agent hand-off and
  control lease design.
- A desktop `ComputerActuator` that needs no server (X11, macOS, Windows): use
  `McpComputerActuator`, or supply your own actuator.
- `ComputerUseToolset` members for paths, modified moves and targeted clicks.
- A computer call answered without any screenshot in the session's history — the kill switch
  refused its capture before any earlier call was answered — still fails the next request.
- The governed arguments of a click name its pixel, not the element it resolves to, and carry
  no screenshot as evidence.
- A lane held for a whole batch rather than for each call.
- `ScrollBy` and side buttons on `McpComputerActuator`; OpenAI's `scroll` units are not
  documented beyond integers.
- `McpComputerActuator::perform_batch` over the server's `run_steps`, which checks every step
  before any runs.
- `read_console` and `read_network` need a browser automation layer that captures console and
  network events, such as the Chrome DevTools Protocol.
