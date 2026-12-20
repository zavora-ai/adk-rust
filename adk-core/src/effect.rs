//! Effect classes: what a tool does to the world, ordered by gravity.
//!
//! [`EffectClass`] is the governance taxonomy every runtime shares: a tool reports its class
//! with [`Tool::effect_class`](crate::Tool::effect_class), a model may declare one through an
//! intent argument, and a policy reads [`PolicyCall::effective_effect`](crate::PolicyCall::effective_effect),
//! which is the graver of the two — a declaration only ever raises gravity (spec 3.8 V-I2).
//! `adk_kernel::drivers::EffectClass` is this type.

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::{AdkError, ErrorCategory, ErrorComponent, ToolEffect};

/// What a tool does to the world, ordered by gravity, lowest first:
/// `Read < WriteLocal < Execute < ScheduleWithOthers < SendExternal < PublishPublic <
/// Financial < Delete < SystemChange < Other`.
///
/// [`Other`](Self::Other) — an effect nobody declared — is the gravest, so an unknown effect
/// is never treated as a lighter one. [`PublishPublic`](Self::PublishPublic) and
/// [`Financial`](Self::Financial) are never auto-allowed ([`is_never_auto_allowed`](Self::is_never_auto_allowed)).
///
/// # Example
///
/// ```rust
/// use adk_core::EffectClass;
///
/// let class: EffectClass = "send_external".parse().unwrap();
/// assert_eq!(class.to_string(), "send_external");
/// assert!(EffectClass::Execute > EffectClass::WriteLocal);
///
/// // A declaration raises the class and never lowers it.
/// assert_eq!(class.raised_by(Some(EffectClass::Read)), EffectClass::SendExternal);
/// assert_eq!(class.raised_by(Some(EffectClass::Financial)), EffectClass::Financial);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EffectClass {
    /// Reads without changing anything.
    Read,
    /// Changes the user's own data on the host or in the service, such as a draft.
    WriteLocal,
    /// Schedules something that involves other people, such as a meeting.
    ScheduleWithOthers,
    /// Sends something to someone outside, such as an email.
    SendExternal,
    /// Publishes something anyone can see.
    PublishPublic,
    /// Moves money.
    Financial,
    /// Deletes something.
    Delete,
    /// Anything else, and every effect nobody declared; the gravest class.
    Other,
    /// Runs a program or code, such as a shell command.
    Execute,
    /// Changes the system itself: settings, installed software, accounts.
    SystemChange,
}

impl EffectClass {
    /// Every class, lowest gravity first.
    ///
    /// A slice, not an array, so a class added in a minor release does not change its type.
    pub const ALL: &'static [EffectClass] = &[
        Self::Read,
        Self::WriteLocal,
        Self::Execute,
        Self::ScheduleWithOthers,
        Self::SendExternal,
        Self::PublishPublic,
        Self::Financial,
        Self::Delete,
        Self::SystemChange,
        Self::Other,
    ];

    /// The class's rank in [`ALL`](Self::ALL): its gravity.
    fn gravity(self) -> u8 {
        match self {
            Self::Read => 0,
            Self::WriteLocal => 1,
            Self::Execute => 2,
            Self::ScheduleWithOthers => 3,
            Self::SendExternal => 4,
            Self::PublishPublic => 5,
            Self::Financial => 6,
            Self::Delete => 7,
            Self::SystemChange => 8,
            Self::Other => 9,
        }
    }

    /// The class's name as a manifest or an intent argument writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::WriteLocal => "write_local",
            Self::Execute => "execute",
            Self::ScheduleWithOthers => "schedule_with_others",
            Self::SendExternal => "send_external",
            Self::PublishPublic => "publish_public",
            Self::Financial => "financial",
            Self::Delete => "delete",
            Self::SystemChange => "system_change",
            Self::Other => "other",
        }
    }

    /// The class a tool's [`ToolEffect`] implies when it declares no class: [`Read`](Self::Read)
    /// for [`ToolEffect::ReadOnly`], [`Other`](Self::Other) for every effect that changes
    /// something, since what it changes is not declared.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::{EffectClass, ToolEffect};
    ///
    /// assert_eq!(EffectClass::from_tool_effect(ToolEffect::ReadOnly), EffectClass::Read);
    /// assert_eq!(EffectClass::from_tool_effect(ToolEffect::Idempotent), EffectClass::Other);
    /// ```
    pub fn from_tool_effect(effect: ToolEffect) -> Self {
        match effect {
            ToolEffect::ReadOnly => Self::Read,
            ToolEffect::Idempotent | ToolEffect::NonIdempotent => Self::Other,
        }
    }

    /// The [`ToolEffect`] a tool of this class reports: `ReadOnly` for [`Read`](Self::Read),
    /// `NonIdempotent` for every other class, so a call that changes something is never
    /// retried and is recorded in the action ledger.
    pub fn tool_effect(self) -> ToolEffect {
        match self {
            Self::Read => ToolEffect::ReadOnly,
            _ => ToolEffect::NonIdempotent,
        }
    }

    /// Whether no mode, standing rule or run-wide approval may allow a call of this class
    /// without a person deciding it (spec 3.2 K-I9).
    pub fn is_never_auto_allowed(self) -> bool {
        matches!(self, Self::PublishPublic | Self::Financial)
    }

    /// How strictly the harness treats the class: 0 for reads, 1 for changes a standing rule
    /// may allow, 2 for the classes never auto-allowed. A project manifest may only keep or
    /// raise a tool's strictness.
    pub fn strictness(self) -> u8 {
        match self {
            Self::Read => 0,
            Self::PublishPublic | Self::Financial => 2,
            _ => 1,
        }
    }

    /// The graver of this class and `declared`: a declaration raises the class and never
    /// lowers it (spec 3.8 V-I2).
    ///
    /// Gravity is not [`strictness`](Self::strictness): a [`Financial`](Self::Financial) tool
    /// declared [`Delete`](Self::Delete) is graver, yet only `Financial` is never auto-allowed,
    /// so a policy checks [`is_never_auto_allowed`](Self::is_never_auto_allowed) on every class
    /// it was given ([`PolicyCall::is_never_auto_allowed`](crate::PolicyCall::is_never_auto_allowed)).
    #[must_use]
    pub fn raised_by(self, declared: Option<EffectClass>) -> Self {
        declared.map_or(self, |declared| self.max(declared))
    }
}

impl PartialOrd for EffectClass {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Orders by gravity, not by declaration: the declaration order keeps the discriminants the
/// eight original classes had in `adk-kernel`.
impl Ord for EffectClass {
    fn cmp(&self, other: &Self) -> Ordering {
        self.gravity().cmp(&other.gravity())
    }
}

impl fmt::Display for EffectClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The error of parsing an [`EffectClass`] from a name no class has.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown effect class `{text}`; use one of {}", EffectClass::ALL.iter().map(|class| class.as_str()).collect::<Vec<_>>().join(", "))]
#[non_exhaustive]
pub struct UnknownEffectClass {
    /// The text that named no class.
    pub text: String,
}

impl From<UnknownEffectClass> for AdkError {
    fn from(error: UnknownEffectClass) -> Self {
        AdkError::new(
            ErrorComponent::Tool,
            ErrorCategory::InvalidInput,
            "tool.unknown_effect_class",
            error.to_string(),
        )
    }
}

/// Parses a class name, ignoring case, surrounding space, and `-` in place of `_`.
impl FromStr for EffectClass {
    type Err = UnknownEffectClass;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let normalized = text.trim().to_ascii_lowercase().replace('-', "_");
        Self::ALL
            .iter()
            .copied()
            .find(|class| class.as_str() == normalized)
            .ok_or_else(|| UnknownEffectClass { text: text.to_string() })
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn names_round_trip_and_serde_matches_them() {
        for &class in EffectClass::ALL {
            assert_eq!(class.as_str().parse::<EffectClass>().unwrap(), class);
            assert_eq!(serde_json::to_value(class).unwrap(), class.as_str());
        }
        assert_eq!(" System-Change ".parse::<EffectClass>().unwrap(), EffectClass::SystemChange);
        let error = "teleport".parse::<EffectClass>().unwrap_err();
        assert!(error.to_string().contains("system_change"), "{error}");
        assert_eq!(AdkError::from(error).code, "tool.unknown_effect_class");
    }

    #[test]
    fn all_is_in_gravity_order_and_other_is_gravest() {
        assert!(EffectClass::ALL.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(EffectClass::ALL.iter().max(), Some(&EffectClass::Other));
        assert_eq!(EffectClass::ALL.iter().min(), Some(&EffectClass::Read));
    }

    /// `ALL` is a slice, so adding a class keeps its type (wave A review A-CORE-6).
    #[test]
    fn all_is_a_slice_whose_type_does_not_name_the_class_count() {
        let all: &'static [EffectClass] = EffectClass::ALL;
        assert_eq!(all.len(), 10);
        let error = "teleport".parse::<EffectClass>().unwrap_err();
        assert_eq!(error.text, "teleport");
        for class in all {
            assert!(error.to_string().contains(class.as_str()), "{error}");
        }
    }

    #[test]
    fn a_tool_effect_implies_a_class_and_back() {
        assert_eq!(EffectClass::from_tool_effect(ToolEffect::NonIdempotent), EffectClass::Other);
        for &class in EffectClass::ALL {
            assert_eq!(class.tool_effect() == ToolEffect::ReadOnly, class == EffectClass::Read);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// Spec 3.8 V-I2: the effective class is the graver of the declared and the tool's
        /// class, so a declaration never lowers it.
        #[test]
        fn a_declaration_never_lowers_the_class(
            class in proptest::sample::select(EffectClass::ALL.to_vec()),
            declared in proptest::option::of(proptest::sample::select(EffectClass::ALL.to_vec())),
        ) {
            let effective = class.raised_by(declared);
            prop_assert!(effective >= class);
            prop_assert!(declared.is_none_or(|declared| effective >= declared));
            prop_assert!(effective == class || Some(effective) == declared);

            let mut call = crate::PolicyCall::new().with_effect_class(class);
            if let Some(declared) = declared {
                call = call.with_declared_effect(declared);
            }
            prop_assert_eq!(call.effective_effect(), effective);
            prop_assert!(!class.is_never_auto_allowed() || call.is_never_auto_allowed());
        }
    }
}
