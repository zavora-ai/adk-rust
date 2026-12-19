//! Conformance cases for [`ComputerActuator`] implementations.
//!
//! | Case | Contract |
//! |------|----------|
//! | [`unsupported_actions_are_refused`] | An action of a kind the actuator does not support, or a click on a target it does not resolve, fails and reaches nothing |
//! | [`a_batch_stops_at_its_first_failure`] | `perform_batch` performs in order, stops at the first action that fails, reports the outputs before it, and performs nothing after it |
//! | [`screenshots_match_the_display_size`] | A screenshot is as large as `display_size` says |
//!
//! The cases act at the centre of the display, so run the suite against a test environment,
//! never a person's desktop.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use crate::{
    ActuationOutput, ComputerAction, ComputerActionKind, ComputerActuator, ExtraMouseButton,
    MouseButton, ScreenPoint, ScreenTarget, ScrollDirection,
};

/// Opens a [`ComputerActuator`] over a test environment for the conformance suite.
///
/// # Example
///
/// ```rust
/// use std::sync::{Arc, Mutex};
/// use adk_core::conformance::ComputerActuatorHarness;
/// use adk_core::{
///     ActuationOutput, AdkError, ComputerAction, ComputerActionKind, ComputerActuator, Result,
///     async_trait,
/// };
///
/// /// Types into a test field and refuses every other action.
/// #[derive(Default)]
/// struct Keyboard(Mutex<Vec<String>>);
///
/// #[async_trait]
/// impl ComputerActuator for Keyboard {
///     fn display_size(&self) -> Option<(u32, u32)> {
///         None
///     }
///
///     fn supports(&self, kind: ComputerActionKind) -> bool {
///         kind == ComputerActionKind::Type
///     }
///
///     async fn perform(&self, action: ComputerAction) -> Result<ActuationOutput> {
///         match action {
///             ComputerAction::Type { text } => {
///                 self.0.lock().unwrap().push(text);
///                 Ok(ActuationOutput::Done)
///             }
///             other => Err(AdkError::tool(format!("cannot perform {:?}", other.kind()))),
///         }
///     }
/// }
///
/// struct Harness(Arc<Keyboard>);
///
/// #[async_trait]
/// impl ComputerActuatorHarness for Harness {
///     async fn open(&self) -> Arc<dyn ComputerActuator> {
///         self.0.clone()
///     }
///
///     async fn effects(&self) -> usize {
///         self.0.0.lock().unwrap().len()
///     }
/// }
///
/// // In a test module: adk_core::computer_actuator_conformance_tests! {
/// //     harness = Harness(Arc::new(Keyboard::default())),
/// // }
/// ```
#[async_trait]
pub trait ComputerActuatorHarness: Send + Sync {
    /// Opens an actuator over a test environment. Panics when it cannot be opened.
    async fn open(&self) -> Arc<dyn ComputerActuator>;

    /// How many actions that change something the environments of this harness have received
    /// so far: clicks, moves, drags, scrolls, keys and text, not screenshots or cursor queries.
    async fn effects(&self) -> usize;
}

/// Every action kind. `sample` matches each one, so a new kind does not compile until it has a
/// sample action.
const KINDS: [ComputerActionKind; 18] = [
    ComputerActionKind::Screenshot,
    ComputerActionKind::Zoom,
    ComputerActionKind::Click,
    ComputerActionKind::Drag,
    ComputerActionKind::MoveTo,
    ComputerActionKind::MouseDown,
    ComputerActionKind::MouseUp,
    ComputerActionKind::CursorPosition,
    ComputerActionKind::Scroll,
    ComputerActionKind::Type,
    ComputerActionKind::Key,
    ComputerActionKind::HoldKey,
    ComputerActionKind::Wait,
    ComputerActionKind::DragPath,
    ComputerActionKind::ScrollBy,
    ComputerActionKind::ExtraButton,
    ComputerActionKind::MoveWith,
    ComputerActionKind::ClickTarget,
];

fn centre(actuator: &dyn ComputerActuator) -> ScreenPoint {
    let (width, height) = actuator.display_size().unwrap_or((2, 2));
    ScreenPoint::new(i64::from(width / 2), i64::from(height / 2))
}

/// An action of `kind` at `at`.
fn sample(kind: ComputerActionKind, at: ScreenPoint) -> ComputerAction {
    let beside = ScreenPoint::new(at.x + 1, at.y + 1);
    match kind {
        ComputerActionKind::Screenshot => ComputerAction::Screenshot,
        ComputerActionKind::Zoom => ComputerAction::Zoom { region: [0, 0, at.x, at.y] },
        ComputerActionKind::Click => ComputerAction::Click {
            button: MouseButton::Left,
            count: 1,
            at: Some(at),
            modifiers: Vec::new(),
        },
        ComputerActionKind::Drag => {
            ComputerAction::Drag { from: at, to: beside, modifiers: Vec::new() }
        }
        ComputerActionKind::MoveTo => ComputerAction::MoveTo { at },
        ComputerActionKind::MouseDown => ComputerAction::MouseDown,
        ComputerActionKind::MouseUp => ComputerAction::MouseUp,
        ComputerActionKind::CursorPosition => ComputerAction::CursorPosition,
        ComputerActionKind::Scroll => ComputerAction::Scroll {
            at: Some(at),
            direction: ScrollDirection::Down,
            amount: 1,
            modifiers: Vec::new(),
        },
        ComputerActionKind::Type => ComputerAction::Type { text: "a".into() },
        ComputerActionKind::Key => ComputerAction::Key { keys: "Escape".into(), repeat: 1 },
        ComputerActionKind::HoldKey => {
            ComputerAction::HoldKey { keys: "shift".into(), duration: Duration::from_millis(10) }
        }
        ComputerActionKind::Wait => ComputerAction::Wait { duration: Duration::from_millis(1) },
        ComputerActionKind::DragPath => {
            ComputerAction::DragPath { path: vec![at, beside], modifiers: Vec::new() }
        }
        ComputerActionKind::ScrollBy => {
            ComputerAction::ScrollBy { at: Some(at), dx: 0, dy: 10, modifiers: Vec::new() }
        }
        ComputerActionKind::ExtraButton => {
            ComputerAction::ExtraButton { button: ExtraMouseButton::Back, at: Some(at) }
        }
        ComputerActionKind::MoveWith => {
            ComputerAction::MoveWith { at, modifiers: vec!["shift".into()] }
        }
        ComputerActionKind::ClickTarget => ComputerAction::ClickTarget {
            target: ScreenTarget::Point(at),
            button: MouseButton::Left,
            count: 1,
        },
    }
}

/// An action of a kind the actuator does not support, or a click on a target it does not
/// resolve, fails and reaches nothing; an actuator resolves targets only for a kind it supports.
pub async fn unsupported_actions_are_refused<H: ComputerActuatorHarness + ?Sized>(harness: &H) {
    let actuator = harness.open().await;
    let at = centre(actuator.as_ref());
    let before = harness.effects().await;

    for kind in KINDS.into_iter().filter(|kind| !actuator.supports(*kind)) {
        let outcome = actuator.perform(sample(kind, at)).await;
        assert!(outcome.is_err(), "{kind:?} is not supported, yet it was performed");
    }
    let targets = [
        ScreenTarget::Element { reference: "conformance-e0".into() },
        ScreenTarget::Text { label: "Conformance".into() },
        ScreenTarget::Point(at),
    ];
    for target in targets {
        if actuator.supports_target(&target) {
            assert!(
                actuator.supports(ComputerActionKind::ClickTarget),
                "{target:?} is supported, but ClickTarget is not"
            );
            continue;
        }
        let action = ComputerAction::ClickTarget {
            target: target.clone(),
            button: MouseButton::Left,
            count: 1,
        };
        let outcome = actuator.perform(action).await;
        assert!(outcome.is_err(), "{target:?} is not supported, yet it was clicked");
    }

    assert_eq!(harness.effects().await, before, "a refused action reached the environment");
}

/// `perform_batch` performs in order, stops at the first action that fails, reports the outputs
/// before it, and performs nothing after it. The failing action is a click with a modifier no
/// actuator knows, which every actuator refuses.
pub async fn a_batch_stops_at_its_first_failure<H: ComputerActuatorHarness + ?Sized>(harness: &H) {
    let actuator = harness.open().await;
    let at = centre(actuator.as_ref());
    // A change the environment counts when the actuator can make one, else a screenshot.
    let changing = [ComputerActionKind::MoveTo, ComputerActionKind::Type, ComputerActionKind::Key]
        .into_iter()
        .find(|kind| actuator.supports(*kind));
    let (first, changes) = match changing {
        Some(kind) => (sample(kind, at), 1),
        None if actuator.supports(ComputerActionKind::Screenshot) => {
            (ComputerAction::Screenshot, 0)
        }
        None => return,
    };
    let failing = ComputerAction::Click {
        button: MouseButton::Left,
        count: 1,
        at: Some(at),
        modifiers: vec!["conformance-unknown-modifier".into()],
    };
    let before = harness.effects().await;

    let batch = actuator.perform_batch(vec![first.clone(), failing, first]).await;

    assert_eq!(batch.outputs.len(), 1, "the batch did not stop at its failing action");
    assert!(batch.failure.is_some(), "a click with an unknown modifier was performed");
    assert_eq!(
        harness.effects().await - before,
        changes,
        "the batch changed the environment after its failing action"
    );
}

/// A screenshot is as large as [`ComputerActuator::display_size`] says.
pub async fn screenshots_match_the_display_size<H: ComputerActuatorHarness + ?Sized>(harness: &H) {
    let actuator = harness.open().await;
    let (Some(size), true) =
        (actuator.display_size(), actuator.supports(ComputerActionKind::Screenshot))
    else {
        return;
    };
    match actuator.perform(ComputerAction::Screenshot).await {
        Ok(ActuationOutput::Image(shot)) => assert_eq!((shot.width, shot.height), size),
        other => panic!("a screenshot answered {other:?}"),
    }
}
