//! The budget tree: programme → batch → slot ceilings that hold across processes.
//!
//! A [`BudgetLedger`] holds spend against every node of a [`BudgetPath`] at once, so one
//! slot's worst case is checked against its batch's and its programme's ceilings together:
//!
//! 1. [`reserve`](BudgetLedger::reserve) holds the worst case of a call — retries included,
//!    [`worst_case_micro_usd`] — under a caller's claim string, or fails with
//!    [`BUDGET_CEILING_EXCEEDED_CODE`]. A second reserve with the same claim returns the first
//!    hold, so a replayed slot never holds or charges twice.
//! 2. [`charge`](BudgetLedger::charge) settles the hold with [`Charge::Known`] once the cost is
//!    known, or keeps it with [`Charge::Uncertain`] when the provider was called and its
//!    outcome is unknown.
//! 3. [`reconcile`](BudgetLedger::reconcile) matches the holds to a provider [`Statement`] by
//!    request ID, or by claim, settles uncertain holds, and reports what the statement does
//!    not explain.
//!
//! | Hold state | Counts against its nodes |
//! |------------|--------------------------|
//! | [`Held`](BudgetHoldState::Held) | Its amount, until its time to live passes |
//! | [`Uncertain`](BudgetHoldState::Uncertain) | Its amount, until reconciliation settles it; never released by a time to live |
//! | [`Charged`](BudgetHoldState::Charged) | The charged amount, in the windows that contain the charge |
//!
//! Every node may carry a ceiling over its whole life or over a day or month in an IANA time
//! zone ([`BudgetWindow`]); zones other than UTC need the `cron` feature, which brings in the
//! time-zone database. [`SpendMirroredBudgetLedger`] also holds every reservation in a
//! [`SpendLedger`], so run budgets, spend limits and the developer panel see the same spend.
//!
//! Amounts are integer micro-USD (`1_000_000` is one US dollar).

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::{
    AdkError, Clock, DEFAULT_RESERVATION_TTL, ErrorCategory, ErrorComponent, ErrorDetails, Receipt,
    ReservationId, Result, SpendKey, SpendLedger, SystemClock,
};

/// The error code of a reservation that would take a node of its path past its ceiling.
pub const BUDGET_CEILING_EXCEEDED_CODE: &str = "budget.ceiling_exceeded";

/// The separator of [`BudgetPath::storage_key`]; segments may not contain it.
const SEGMENT_END: char = '\u{1f}';

/// A node of the budget tree, outermost first: programme → batch → slot.
///
/// A path has at least one segment, and no segment is empty or holds a control character.
///
/// # Example
///
/// ```rust
/// use adk_core::BudgetPath;
///
/// let slot = BudgetPath::new(["suave", "series-1", "slot-03"])?;
/// let batch = slot.parent().unwrap();
/// assert!(batch.contains(&slot) && !slot.contains(&batch));
/// assert_eq!(slot.to_string(), "suave/series-1/slot-03");
/// # Ok::<(), adk_core::AdkError>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "Vec<String>", into = "Vec<String>")]
pub struct BudgetPath(Vec<String>);

impl BudgetPath {
    /// The path of `segments`, outermost first.
    ///
    /// # Errors
    ///
    /// Returns `budget.invalid_path` when there is no segment, or a segment is empty or holds
    /// a control character.
    pub fn new<I, S>(segments: I) -> Result<Self>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let segments: Vec<String> = segments.into_iter().map(Into::into).collect();
        if segments.is_empty() {
            return Err(BudgetError::InvalidPath("a budget path needs a segment".into()).into());
        }
        if let Some(bad) = segments
            .iter()
            .find(|segment| segment.is_empty() || segment.chars().any(char::is_control))
        {
            return Err(BudgetError::InvalidPath(format!(
                "segment {bad:?} is empty or holds a control character"
            ))
            .into());
        }
        Ok(Self(segments))
    }

    /// The path one level below this one.
    ///
    /// # Errors
    ///
    /// As [`new`](Self::new).
    pub fn child(&self, segment: impl Into<String>) -> Result<Self> {
        let mut segments = self.0.clone();
        segments.push(segment.into());
        Self::new(segments)
    }

    /// The segments, outermost first.
    pub fn segments(&self) -> &[String] {
        &self.0
    }

    /// The path one level up, or `None` for a root.
    pub fn parent(&self) -> Option<Self> {
        (self.0.len() > 1).then(|| Self(self.0[..self.0.len() - 1].to_vec()))
    }

    /// Whether `other` is this node or below it.
    pub fn contains(&self, other: &BudgetPath) -> bool {
        other.0.starts_with(&self.0)
    }

    /// The nodes from the root down to this one.
    pub fn nodes(&self) -> impl Iterator<Item = BudgetPath> + '_ {
        (1..=self.0.len()).map(|depth| Self(self.0[..depth].to_vec()))
    }

    /// A text key in which a node's key is a prefix of the key of every path below it: each
    /// segment followed by the unit separator. Stores index paths by it.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::BudgetPath;
    ///
    /// let batch = BudgetPath::new(["suave", "series-1"])?;
    /// let slot = batch.child("slot-03")?;
    /// assert!(slot.storage_key().starts_with(&batch.storage_key()));
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    pub fn storage_key(&self) -> String {
        self.0.iter().flat_map(|segment| segment.chars().chain([SEGMENT_END])).collect()
    }
}

impl TryFrom<Vec<String>> for BudgetPath {
    type Error = String;

    fn try_from(segments: Vec<String>) -> std::result::Result<Self, Self::Error> {
        Self::new(segments).map_err(|error| error.message)
    }
}

impl From<BudgetPath> for Vec<String> {
    fn from(path: BudgetPath) -> Self {
        path.0
    }
}

impl fmt::Display for BudgetPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.join("/"))
    }
}

/// The window a node's ceiling sums charges over.
///
/// # Example
///
/// ```rust
/// use adk_core::BudgetWindow;
/// use chrono::{TimeZone, Utc};
///
/// let at = Utc.with_ymd_and_hms(2026, 10, 15, 17, 30, 0).unwrap();
/// assert_eq!(
///     BudgetWindow::month_in("UTC").start(at)?,
///     Some(Utc.with_ymd_and_hms(2026, 10, 1, 0, 0, 0).unwrap())
/// );
/// assert_eq!(BudgetWindow::Lifetime.start(at)?, None);
/// # Ok::<(), adk_core::AdkError>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "period", rename_all = "camelCase")]
#[non_exhaustive]
pub enum BudgetWindow {
    /// Every charge.
    Lifetime,
    /// The calendar day in `time_zone`.
    #[serde(rename_all = "camelCase")]
    Day {
        /// An IANA time zone, such as `Africa/Nairobi`, or `UTC`.
        time_zone: String,
    },
    /// The calendar month in `time_zone`.
    #[serde(rename_all = "camelCase")]
    Month {
        /// An IANA time zone, such as `Africa/Nairobi`, or `UTC`.
        time_zone: String,
    },
}

impl BudgetWindow {
    /// The calendar day in the IANA time zone `time_zone`.
    pub fn day_in(time_zone: impl Into<String>) -> Self {
        Self::Day { time_zone: time_zone.into() }
    }

    /// The calendar month in the IANA time zone `time_zone`.
    pub fn month_in(time_zone: impl Into<String>) -> Self {
        Self::Month { time_zone: time_zone.into() }
    }

    /// The inclusive start of the window that contains `at`, or `None` for
    /// [`Lifetime`](Self::Lifetime).
    ///
    /// # Errors
    ///
    /// Returns `budget.time_zone` when the time zone is not an IANA name, or is not `UTC`
    /// and the `cron` feature is off.
    pub fn start(&self, at: DateTime<Utc>) -> Result<Option<DateTime<Utc>>> {
        let (time_zone, month) = match self {
            Self::Lifetime => return Ok(None),
            Self::Day { time_zone } => (time_zone, false),
            Self::Month { time_zone } => (time_zone, true),
        };
        let first = |date: NaiveDate| if month { date.with_day(1).unwrap_or(date) } else { date };
        if matches!(time_zone.as_str(), "UTC" | "Etc/UTC") {
            return Ok(Some(first(at.date_naive()).and_time(NaiveTime::MIN).and_utc()));
        }
        zoned_start(time_zone, at, first).map(Some)
    }
}

#[cfg(feature = "cron")]
fn zoned_start(
    time_zone: &str,
    at: DateTime<Utc>,
    first: impl Fn(NaiveDate) -> NaiveDate,
) -> Result<DateTime<Utc>> {
    use chrono::TimeZone;

    let zone: chrono_tz::Tz =
        time_zone.parse().map_err(|_| BudgetError::TimeZone(time_zone.to_string()))?;
    let midnight = first(at.with_timezone(&zone).date_naive()).and_time(NaiveTime::MIN);
    // A daylight-saving change can skip local midnight; the window then starts an hour later.
    [midnight, midnight + chrono::Duration::hours(1)]
        .into_iter()
        .find_map(|local| zone.from_local_datetime(&local).earliest())
        .map(|start| start.with_timezone(&Utc))
        .ok_or_else(|| BudgetError::TimeZone(time_zone.to_string()).into())
}

#[cfg(not(feature = "cron"))]
fn zoned_start(
    time_zone: &str,
    _at: DateTime<Utc>,
    _first: impl Fn(NaiveDate) -> NaiveDate,
) -> Result<DateTime<Utc>> {
    Err(BudgetError::TimeZone(format!("{time_zone} (enable the `cron` feature of adk-core)"))
        .into())
}

/// One ceiling: the charges and live holds at or below `path`, within `window`, must not
/// exceed `max_micro_usd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct BudgetCeiling {
    /// The node the ceiling bounds.
    pub path: BudgetPath,
    /// The most the node may consume in one window, in micro-USD.
    pub max_micro_usd: u64,
    /// The window charges are summed over.
    pub window: BudgetWindow,
}

/// The ceilings of a budget tree.
///
/// # Example
///
/// ```rust
/// use adk_core::{BudgetCeilings, BudgetPath, BudgetWindow};
///
/// let programme = BudgetPath::new(["suave"])?;
/// let batch = programme.child("series-1")?;
/// let ceilings = BudgetCeilings::new()
///     .ceiling_per(programme.clone(), 300_000_000, BudgetWindow::month_in("Africa/Nairobi"))
///     .ceiling(batch.clone(), 20_000_000);
/// assert_eq!(ceilings.applicable(&batch.child("slot-03")?).count(), 2);
/// # Ok::<(), adk_core::AdkError>(())
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetCeilings {
    ceilings: Vec<BudgetCeiling>,
}

impl BudgetCeilings {
    /// No ceilings: every reservation is granted.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a ceiling of `max_micro_usd` on `path` over its whole life.
    #[must_use]
    pub fn ceiling(self, path: BudgetPath, max_micro_usd: u64) -> Self {
        self.ceiling_per(path, max_micro_usd, BudgetWindow::Lifetime)
    }

    /// Adds a ceiling of `max_micro_usd` on `path` within each `window`.
    #[must_use]
    pub fn ceiling_per(
        mut self,
        path: BudgetPath,
        max_micro_usd: u64,
        window: BudgetWindow,
    ) -> Self {
        self.ceilings.push(BudgetCeiling { path, max_micro_usd, window });
        self
    }

    /// Every ceiling.
    pub fn iter(&self) -> impl Iterator<Item = &BudgetCeiling> {
        self.ceilings.iter()
    }

    /// The ceilings a reservation at `path` is checked against: those of `path` and its
    /// ancestors.
    pub fn applicable<'a>(
        &'a self,
        path: &'a BudgetPath,
    ) -> impl Iterator<Item = &'a BudgetCeiling> + 'a {
        self.ceilings.iter().filter(move |ceiling| ceiling.path.contains(path))
    }
}

/// Where a [`BudgetHold`] is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
#[non_exhaustive]
pub enum BudgetHoldState {
    /// Reserved and not yet charged; counts until `expires_at`.
    #[serde(rename_all = "camelCase")]
    Held {
        /// When the hold stops counting if it is never charged.
        expires_at: DateTime<Utc>,
    },
    /// The provider was called and its outcome is unknown; counts until reconciliation.
    Uncertain,
    /// Settled at `micro_usd`.
    #[serde(rename_all = "camelCase")]
    Charged {
        /// The amount charged.
        micro_usd: u64,
        /// When it was charged; the windows that contain it count it.
        charged_at: DateTime<Utc>,
    },
}

/// One reservation in a [`BudgetLedger`], named by its caller's claim.
///
/// # Example
///
/// ```rust
/// use adk_core::{BudgetLedger, BudgetPath, Charge, InMemoryBudgetLedger};
///
/// # async fn demo() -> adk_core::Result<()> {
/// let ledger = InMemoryBudgetLedger::default();
/// let slot = BudgetPath::new(["suave", "series-1", "slot-03"])?;
/// let hold = ledger.reserve(&slot, "series-1/slot-03/artwork", 90_000).await?;
/// ledger.charge(hold.with_request_id("req_7f2"), Charge::Known(41_250)).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct BudgetHold {
    /// The node the hold counts against, with every node above it.
    pub path: BudgetPath,
    /// The caller's claim: one hold per claim.
    pub claim: String,
    /// The amount held: the call's worst case.
    pub amount_micro_usd: u64,
    /// Where the hold is.
    pub state: BudgetHoldState,
    /// The provider's IDs of the requests the hold paid for, which reconciliation matches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub request_ids: Vec<String>,
    /// When the hold was reserved.
    pub reserved_at: DateTime<Utc>,
}

impl BudgetHold {
    /// A new hold of `amount_micro_usd` at `path` under `claim`, reserved at `now` and held
    /// until `expires_at`. Ledgers build holds with it.
    pub fn held(
        path: BudgetPath,
        claim: impl Into<String>,
        amount_micro_usd: u64,
        now: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) -> Self {
        Self {
            path,
            claim: claim.into(),
            amount_micro_usd,
            state: BudgetHoldState::Held { expires_at },
            request_ids: Vec::new(),
            reserved_at: now,
        }
    }

    /// Adds the provider's ID of a request the hold paid for; [`BudgetLedger::charge`] records
    /// it for reconciliation.
    #[must_use]
    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        let request_id = request_id.into();
        if !self.request_ids.contains(&request_id) {
            self.request_ids.push(request_id);
        }
        self
    }

    /// Adds the request ID of every receipt that carries one.
    #[must_use]
    pub fn with_receipts(self, receipts: &[Receipt]) -> Self {
        receipts
            .iter()
            .filter_map(|receipt| receipt.request_id.clone())
            .fold(self, Self::with_request_id)
    }

    /// Whether the hold is charged.
    pub fn is_charged(&self) -> bool {
        matches!(self.state, BudgetHoldState::Charged { .. })
    }

    /// What the hold counts against a ceiling whose window starts at `window_start`, at
    /// `now`.
    pub fn counted(&self, window_start: Option<DateTime<Utc>>, now: DateTime<Utc>) -> u64 {
        match &self.state {
            BudgetHoldState::Held { expires_at } if *expires_at > now => self.amount_micro_usd,
            BudgetHoldState::Held { .. } => 0,
            BudgetHoldState::Uncertain => self.amount_micro_usd,
            BudgetHoldState::Charged { micro_usd, charged_at } => {
                if window_start.is_none_or(|start| *charged_at >= start) { *micro_usd } else { 0 }
            }
        }
    }
}

/// How a hold is settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum Charge {
    /// The call cost this many micro-USD; `0` releases a hold whose call never happened.
    Known(u64),
    /// The provider was called and the cost is unknown: the hold keeps counting, past its time
    /// to live, until reconciliation settles it.
    Uncertain,
}

/// One line of a provider's billing statement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct StatementLine {
    /// The provider's request ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// The claim the request carried, for a statement that echoes request metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<String>,
    /// What the request cost.
    pub micro_usd: u64,
}

impl StatementLine {
    /// A line billing `micro_usd` for request `request_id`.
    pub fn request(request_id: impl Into<String>, micro_usd: u64) -> Self {
        Self { request_id: Some(request_id.into()), claim: None, micro_usd }
    }

    /// A line billing `micro_usd` for a request that carried `claim`.
    pub fn for_claim(claim: impl Into<String>, micro_usd: u64) -> Self {
        Self { request_id: None, claim: Some(claim.into()), micro_usd }
    }

    /// Sets the claim the request carried.
    #[must_use]
    pub fn with_claim(mut self, claim: impl Into<String>) -> Self {
        self.claim = Some(claim.into());
        self
    }
}

/// A provider's billing statement, such as a usage export.
///
/// # Example
///
/// ```rust
/// use adk_core::{Statement, StatementLine};
///
/// let statement = Statement::new(vec![
///     StatementLine::request("req_7f2", 41_250),
///     StatementLine::for_claim("series-1/slot-04/artwork", 38_000),
/// ]);
/// assert_eq!(statement.lines.len(), 2);
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Statement {
    /// The billed requests.
    pub lines: Vec<StatementLine>,
}

impl Statement {
    /// A statement of `lines`.
    pub fn new(lines: Vec<StatementLine>) -> Self {
        Self { lines }
    }
}

/// A hold reconciliation settled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SettledHold {
    /// The hold's claim.
    pub claim: String,
    /// The amount the statement billed for it.
    pub micro_usd: u64,
}

/// Billing the ledger does not account for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct UnexplainedLine {
    /// The request ID of a line no hold accounts for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// The claim of the hold whose charge differs, or the line's claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<String>,
    /// What the statement bills.
    pub statement_micro_usd: u64,
    /// What the ledger charged, or `None` when no charged hold accounts for the billing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_micro_usd: Option<u64>,
}

/// What [`BudgetLedger::reconcile`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ReconcileReport {
    /// Claims whose charge equals what the statement bills for them.
    pub matched: Vec<String>,
    /// Uncertain holds, and held ones past their time to live, settled at the billed amount.
    pub settled: Vec<SettledHold>,
    /// Billing that no hold accounts for, or that differs from the charge.
    pub unexplained: Vec<UnexplainedLine>,
    /// Uncertain holds the statement does not mention; they keep counting.
    pub unsettled: Vec<String>,
}

impl ReconcileReport {
    /// The micro-USD the ledger does not explain: the sum of each unexplained line's
    /// difference from what was charged.
    pub fn unexplained_micro_usd(&self) -> u64 {
        self.unexplained.iter().fold(0u64, |total, line| {
            total.saturating_add(
                line.statement_micro_usd.abs_diff(line.recorded_micro_usd.unwrap_or(0)),
            )
        })
    }
}

/// Matches `holds` to `statement` at `now`: a line by its request ID, else by its claim. A
/// charged hold whose lines sum to its charge is matched; an uncertain hold, or a held one
/// past its time to live, is settled at that sum. Ledgers apply [`ReconcileReport::settled`].
///
/// `holds` must include every uncertain hold and every hold a line names.
pub fn reconcile_holds(
    holds: &[BudgetHold],
    statement: &Statement,
    now: DateTime<Utc>,
) -> ReconcileReport {
    let mut report = ReconcileReport::default();
    let mut billed: BTreeMap<&str, u64> = BTreeMap::new();
    for line in &statement.lines {
        let by_request = line.request_id.as_ref().and_then(|id| {
            holds.iter().find(|hold| hold.request_ids.iter().any(|known| known == id))
        });
        let hold = by_request.or_else(|| {
            line.claim.as_ref().and_then(|claim| holds.iter().find(|hold| &hold.claim == claim))
        });
        match hold {
            Some(hold) => {
                let total = billed.entry(hold.claim.as_str()).or_default();
                *total = total.saturating_add(line.micro_usd);
            }
            None => report.unexplained.push(UnexplainedLine {
                request_id: line.request_id.clone(),
                claim: line.claim.clone(),
                statement_micro_usd: line.micro_usd,
                recorded_micro_usd: None,
            }),
        }
    }
    for (claim, total) in &billed {
        let Some(hold) = holds.iter().find(|hold| hold.claim == *claim) else {
            continue;
        };
        let settled = SettledHold { claim: claim.to_string(), micro_usd: *total };
        match &hold.state {
            BudgetHoldState::Charged { micro_usd, .. } if micro_usd == total => {
                report.matched.push(claim.to_string());
            }
            BudgetHoldState::Charged { micro_usd, .. } => {
                report.unexplained.push(UnexplainedLine {
                    request_id: None,
                    claim: Some(claim.to_string()),
                    statement_micro_usd: *total,
                    recorded_micro_usd: Some(*micro_usd),
                });
            }
            BudgetHoldState::Uncertain => report.settled.push(settled),
            BudgetHoldState::Held { expires_at } if *expires_at <= now => {
                report.settled.push(settled);
            }
            BudgetHoldState::Held { .. } => report.unexplained.push(UnexplainedLine {
                request_id: None,
                claim: Some(claim.to_string()),
                statement_micro_usd: *total,
                recorded_micro_usd: None,
            }),
        }
    }
    report.unsettled = holds
        .iter()
        .filter(|hold| hold.state == BudgetHoldState::Uncertain)
        .filter(|hold| !billed.contains_key(hold.claim.as_str()))
        .map(|hold| hold.claim.clone())
        .collect();
    report
}

/// The worst case of a model call: the prompt and `max_output_tokens` at the model's highest
/// applicable rates, times `1 + retries`, rounded up to whole micro-USD.
///
/// # Example
///
/// ```rust
/// use adk_core::worst_case_micro_usd;
///
/// // 12k prompt tokens at $3/M and 4k output tokens at $15/M, with two retries.
/// assert_eq!(worst_case_micro_usd(12_000, 4_000, 3_000_000, 15_000_000, 2), 288_000);
/// ```
pub fn worst_case_micro_usd(
    prompt_tokens: u64,
    max_output_tokens: u64,
    input_micro_usd_per_million: u64,
    output_micro_usd_per_million: u64,
    retries: u32,
) -> u64 {
    let per_million = (u128::from(prompt_tokens) * u128::from(input_micro_usd_per_million))
        .saturating_add(u128::from(max_output_tokens) * u128::from(output_micro_usd_per_million));
    let attempt = per_million.div_ceil(1_000_000);
    u64::try_from(attempt.saturating_mul(u128::from(retries) + 1)).unwrap_or(u64::MAX)
}

/// What a node has consumed, from [`BudgetLedger::usage`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct NodeUsage {
    /// Charges at or below the node within the window.
    pub charged_micro_usd: u64,
    /// Live and uncertain holds at or below the node.
    pub held_micro_usd: u64,
}

impl NodeUsage {
    /// Usage of `charged_micro_usd` charged and `held_micro_usd` held; ledgers build it.
    pub fn new(charged_micro_usd: u64, held_micro_usd: u64) -> Self {
        Self { charged_micro_usd, held_micro_usd }
    }

    /// Charged plus held: what a ceiling is checked against.
    pub fn total(&self) -> u64 {
        self.charged_micro_usd.saturating_add(self.held_micro_usd)
    }
}

/// Failures of budget ledgers. Converts into [`AdkError`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum BudgetError {
    /// The reservation would take a node past its ceiling.
    #[error(
        "budget ceiling of {node} exceeded: {used_micro_usd} micro-USD charged and held plus {requested_micro_usd} requested exceeds {max_micro_usd}. Raise the ceiling, or wait for the window to reset or for holds to settle"
    )]
    CeilingExceeded {
        /// The node whose ceiling refused the reservation.
        node: BudgetPath,
        /// The ceiling.
        max_micro_usd: u64,
        /// What the node had consumed.
        used_micro_usd: u64,
        /// The amount asked for.
        requested_micro_usd: u64,
    },
    /// No hold has the claim.
    #[error("no budget hold has claim '{0}'; reserve before charging")]
    UnknownClaim(String),
    /// The claim is held at another path.
    #[error("claim '{claim}' is held at {held}, not {requested}; a claim names one hold")]
    ClaimConflict {
        /// The claim.
        claim: String,
        /// Where it is held.
        held: BudgetPath,
        /// Where it was asked for.
        requested: BudgetPath,
    },
    /// The hold is already charged at another amount.
    #[error(
        "claim '{claim}' is already charged {micro_usd} micro-USD; a hold is charged once. Reconcile to correct it"
    )]
    AlreadyCharged {
        /// The claim.
        claim: String,
        /// The amount it was charged.
        micro_usd: u64,
    },
    /// The path is not valid.
    #[error("invalid budget path: {0}")]
    InvalidPath(String),
    /// The window's time zone cannot be resolved.
    #[error("unknown or unsupported time zone {0}; use an IANA name such as Africa/Nairobi")]
    TimeZone(String),
    /// The ledger's store failed.
    #[error("budget ledger unavailable: {0}. Nothing is reserved while the ledger is unreachable")]
    Unavailable(String),
}

impl From<BudgetError> for AdkError {
    fn from(error: BudgetError) -> Self {
        let message = error.to_string();
        let (category, code) = match &error {
            BudgetError::CeilingExceeded { .. } => {
                (ErrorCategory::ResourceExhausted, BUDGET_CEILING_EXCEEDED_CODE)
            }
            BudgetError::UnknownClaim(_) => (ErrorCategory::NotFound, "budget.unknown_claim"),
            BudgetError::ClaimConflict { .. } => (ErrorCategory::Conflict, "budget.claim_conflict"),
            BudgetError::AlreadyCharged { .. } => {
                (ErrorCategory::Conflict, "budget.already_charged")
            }
            BudgetError::InvalidPath(_) => (ErrorCategory::InvalidInput, "budget.invalid_path"),
            BudgetError::TimeZone(_) => (ErrorCategory::InvalidInput, "budget.time_zone"),
            BudgetError::Unavailable(_) => {
                (ErrorCategory::Unavailable, "budget.ledger_unavailable")
            }
        };
        let mut details = ErrorDetails::default();
        if let BudgetError::CeilingExceeded {
            node,
            max_micro_usd,
            used_micro_usd,
            requested_micro_usd,
        } = error
        {
            details.metadata.insert("node".to_string(), node.to_string().into());
            details.metadata.insert("max_micro_usd".to_string(), max_micro_usd.into());
            details.metadata.insert("used_micro_usd".to_string(), used_micro_usd.into());
            details.metadata.insert("requested_micro_usd".to_string(), requested_micro_usd.into());
        }
        AdkError::new(ErrorComponent::Guardrail, category, code, message).with_details(details)
    }
}

/// Durable, hierarchical budget: holds a call's worst case against every node of its path,
/// with create-only claims, held uncertain charges and reconciliation.
///
/// Implementations make [`reserve`](Self::reserve) atomic: concurrent reservations, across
/// processes, never together take a node past its ceiling, and of concurrent reservations
/// with one claim exactly one holds.
///
/// # Example
///
/// ```rust
/// use adk_core::{BudgetCeilings, BudgetLedger, BudgetPath, Charge, InMemoryBudgetLedger};
///
/// # async fn demo() -> adk_core::Result<()> {
/// let batch = BudgetPath::new(["suave", "series-1"])?;
/// let ledger = InMemoryBudgetLedger::new(BudgetCeilings::new().ceiling(batch.clone(), 100_000));
///
/// let hold = ledger.reserve(&batch.child("slot-01")?, "slot-01", 90_000).await?;
/// assert!(ledger.reserve(&batch.child("slot-02")?, "slot-02", 20_000).await.is_err());
///
/// // A replayed claim returns the first hold instead of holding again.
/// assert_eq!(ledger.reserve(&batch.child("slot-01")?, "slot-01", 90_000).await?, hold);
/// ledger.charge(hold, Charge::Known(41_250)).await?;
/// ledger.reserve(&batch.child("slot-02")?, "slot-02", 20_000).await?;
/// # Ok(())
/// # }
/// ```
#[async_trait]
pub trait BudgetLedger: fmt::Debug + Send + Sync {
    /// Holds `worst_case_micro_usd` (retries included) against every node on `path`, under
    /// `claim`. A claim already held returns its hold, in whatever state it is, and holds
    /// nothing more.
    ///
    /// # Errors
    ///
    /// Returns [`BUDGET_CEILING_EXCEEDED_CODE`] when a node's ceiling would be exceeded,
    /// `budget.claim_conflict` when the claim is held at another path, `budget.time_zone` for
    /// an unresolvable window, or `budget.ledger_unavailable`. None leaves a hold behind.
    async fn reserve(
        &self,
        path: &BudgetPath,
        claim: &str,
        worst_case_micro_usd: u64,
    ) -> Result<BudgetHold>;

    /// Settles `hold`, recording its request IDs. A held or uncertain hold takes
    /// [`Charge::Known`]; a held one takes [`Charge::Uncertain`]. Charging a charged hold
    /// again with the same amount does nothing, so a replay never charges twice.
    ///
    /// # Errors
    ///
    /// Returns `budget.unknown_claim`, `budget.claim_conflict`, `budget.already_charged` for a
    /// hold charged at another amount or marked uncertain after its charge, or
    /// `budget.ledger_unavailable`.
    async fn charge(&self, hold: BudgetHold, charge: Charge) -> Result<()>;

    /// Matches the holds to `statement` ([`reconcile_holds`]) and charges each settled hold.
    ///
    /// # Errors
    ///
    /// Returns `budget.ledger_unavailable` when the store fails.
    async fn reconcile(&self, statement: &Statement) -> Result<ReconcileReport>;

    /// The hold with `claim`, if any.
    ///
    /// # Errors
    ///
    /// Returns `budget.ledger_unavailable` when the store fails.
    async fn hold(&self, claim: &str) -> Result<Option<BudgetHold>>;

    /// What `node` and everything below it consumed within the window that contains now.
    ///
    /// # Errors
    ///
    /// Returns `budget.time_zone` or `budget.ledger_unavailable`.
    async fn usage(&self, node: &BudgetPath, window: &BudgetWindow) -> Result<NodeUsage>;
}

/// The next state of `stored` charged with `charge` at `now`, or `None` when nothing changes.
/// Ledgers share it so every backend settles holds the same way.
///
/// # Errors
///
/// Returns `budget.claim_conflict` when `charged` is at another path, and
/// `budget.already_charged` when a charged hold is charged again at another amount or marked
/// uncertain.
pub fn next_hold_state(
    stored: &BudgetHold,
    charged: &BudgetHold,
    charge: Charge,
    now: DateTime<Utc>,
) -> Result<Option<BudgetHoldState>> {
    if stored.path != charged.path {
        return Err(BudgetError::ClaimConflict {
            claim: stored.claim.clone(),
            held: stored.path.clone(),
            requested: charged.path.clone(),
        }
        .into());
    }
    Ok(match (&stored.state, charge) {
        (BudgetHoldState::Charged { micro_usd, .. }, Charge::Known(amount))
            if *micro_usd == amount =>
        {
            None
        }
        (BudgetHoldState::Charged { micro_usd, .. }, _) => {
            return Err(BudgetError::AlreadyCharged {
                claim: stored.claim.clone(),
                micro_usd: *micro_usd,
            }
            .into());
        }
        (BudgetHoldState::Uncertain, Charge::Uncertain) => None,
        (BudgetHoldState::Held { .. }, Charge::Uncertain) => Some(BudgetHoldState::Uncertain),
        (BudgetHoldState::Held { .. } | BudgetHoldState::Uncertain, Charge::Known(micro_usd)) => {
            Some(BudgetHoldState::Charged { micro_usd, charged_at: now })
        }
    })
}

fn checked_ttl(now: DateTime<Utc>, ttl: Duration) -> DateTime<Utc> {
    chrono::Duration::from_std(ttl)
        .ok()
        .and_then(|ttl| now.checked_add_signed(ttl))
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

/// Process-local [`BudgetLedger`] for tests, development and single-process work.
///
/// Nothing survives a restart; use `adk_session::SqliteBudgetLedger` or
/// `adk_session::PostgresBudgetLedger` for budgets that span processes.
///
/// # Example
///
/// ```rust
/// use std::time::Duration;
///
/// use adk_core::{BudgetCeilings, BudgetPath, InMemoryBudgetLedger};
///
/// let ledger = InMemoryBudgetLedger::new(
///     BudgetCeilings::new().ceiling(BudgetPath::new(["suave"]).unwrap(), 300_000_000),
/// )
/// .with_reservation_ttl(Duration::from_secs(600));
/// # let _ = ledger;
/// ```
#[derive(Debug)]
pub struct InMemoryBudgetLedger {
    ceilings: BudgetCeilings,
    ttl: Duration,
    clock: Arc<dyn Clock>,
    holds: Mutex<HashMap<String, BudgetHold>>,
}

impl InMemoryBudgetLedger {
    /// A ledger enforcing `ceilings`, with [`DEFAULT_RESERVATION_TTL`].
    pub fn new(ceilings: BudgetCeilings) -> Self {
        Self {
            ceilings,
            ttl: DEFAULT_RESERVATION_TTL,
            clock: Arc::new(SystemClock),
            holds: Mutex::default(),
        }
    }

    /// Sets how long a held reservation counts when it is never charged.
    #[must_use]
    pub fn with_reservation_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// Sets the clock that picks windows and expires holds.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// The ceilings the ledger enforces.
    pub fn ceilings(&self) -> &BudgetCeilings {
        &self.ceilings
    }
}

impl Default for InMemoryBudgetLedger {
    fn default() -> Self {
        Self::new(BudgetCeilings::new())
    }
}

fn used(
    holds: &HashMap<String, BudgetHold>,
    node: &BudgetPath,
    window_start: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> NodeUsage {
    holds.values().filter(|hold| node.contains(&hold.path)).fold(
        NodeUsage::default(),
        |mut usage, hold| {
            let counted = hold.counted(window_start, now);
            if hold.is_charged() {
                usage.charged_micro_usd = usage.charged_micro_usd.saturating_add(counted);
            } else {
                usage.held_micro_usd = usage.held_micro_usd.saturating_add(counted);
            }
            usage
        },
    )
}

#[async_trait]
impl BudgetLedger for InMemoryBudgetLedger {
    async fn reserve(
        &self,
        path: &BudgetPath,
        claim: &str,
        worst_case_micro_usd: u64,
    ) -> Result<BudgetHold> {
        let mut holds = self.holds.lock().await;
        if let Some(hold) = holds.get(claim) {
            if hold.path != *path {
                return Err(BudgetError::ClaimConflict {
                    claim: claim.to_string(),
                    held: hold.path.clone(),
                    requested: path.clone(),
                }
                .into());
            }
            return Ok(hold.clone());
        }
        let now = self.clock.now();
        for ceiling in self.ceilings.applicable(path) {
            let window_start = ceiling.window.start(now)?;
            let used = used(&holds, &ceiling.path, window_start, now).total();
            if used.saturating_add(worst_case_micro_usd) > ceiling.max_micro_usd {
                return Err(BudgetError::CeilingExceeded {
                    node: ceiling.path.clone(),
                    max_micro_usd: ceiling.max_micro_usd,
                    used_micro_usd: used,
                    requested_micro_usd: worst_case_micro_usd,
                }
                .into());
            }
        }
        let hold = BudgetHold::held(
            path.clone(),
            claim,
            worst_case_micro_usd,
            now,
            checked_ttl(now, self.ttl),
        );
        holds.insert(claim.to_string(), hold.clone());
        Ok(hold)
    }

    async fn charge(&self, hold: BudgetHold, charge: Charge) -> Result<()> {
        let mut holds = self.holds.lock().await;
        let stored = holds
            .get_mut(&hold.claim)
            .ok_or_else(|| BudgetError::UnknownClaim(hold.claim.clone()))?;
        let next = next_hold_state(stored, &hold, charge, self.clock.now())?;
        for request_id in hold.request_ids {
            if !stored.request_ids.contains(&request_id) {
                stored.request_ids.push(request_id);
            }
        }
        if let Some(state) = next {
            stored.state = state;
        }
        Ok(())
    }

    async fn reconcile(&self, statement: &Statement) -> Result<ReconcileReport> {
        let mut holds = self.holds.lock().await;
        let now = self.clock.now();
        let snapshot: Vec<BudgetHold> = holds.values().cloned().collect();
        let report = reconcile_holds(&snapshot, statement, now);
        for settled in &report.settled {
            if let Some(hold) = holds.get_mut(&settled.claim) {
                hold.state =
                    BudgetHoldState::Charged { micro_usd: settled.micro_usd, charged_at: now };
            }
        }
        Ok(report)
    }

    async fn hold(&self, claim: &str) -> Result<Option<BudgetHold>> {
        Ok(self.holds.lock().await.get(claim).cloned())
    }

    async fn usage(&self, node: &BudgetPath, window: &BudgetWindow) -> Result<NodeUsage> {
        let now = self.clock.now();
        let window_start = window.start(now)?;
        Ok(used(&*self.holds.lock().await, node, window_start, now))
    }
}

/// A [`BudgetLedger`] whose every reservation also holds in a [`SpendLedger`], so run budgets,
/// spend limits and the developer panel see the same spend.
///
/// A reservation holds in the spend ledger first, under `key`, then in the budget; a refusal
/// by either holds nothing. A known charge commits the spend reservation, and reconciliation
/// commits the amount it settles. An uncertain hold leaves its spend reservation open: the
/// spend ledger stops counting it after its own time to live, while the budget keeps counting
/// it until reconciliation. A spend reservation this process did not make — one from before a
/// restart — is replaced by a zero hold committed at the amount.
///
/// # Example
///
/// ```rust
/// use std::sync::Arc;
///
/// use adk_core::{
///     BudgetLedger, BudgetPath, Charge, InMemoryBudgetLedger, InMemorySpendLedger, SpendKey,
///     SpendLedger, SpendPeriod, SpendMirroredBudgetLedger,
/// };
///
/// # async fn demo() -> adk_core::Result<()> {
/// let spend = Arc::new(InMemorySpendLedger::default());
/// let ledger = SpendMirroredBudgetLedger::new(
///     Arc::new(InMemoryBudgetLedger::default()),
///     spend.clone(),
///     SpendKey::org("suave").with_vendor("openai"),
/// );
/// let hold = ledger.reserve(&BudgetPath::new(["suave", "slot-01"])?, "slot-01", 90_000).await?;
/// ledger.charge(hold, Charge::Known(41_250)).await?;
/// assert_eq!(spend.spent(&SpendKey::org("suave"), SpendPeriod::Lifetime).await?, 41_250);
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct SpendMirroredBudgetLedger {
    budget: Arc<dyn BudgetLedger>,
    spend: Arc<dyn SpendLedger>,
    key: SpendKey,
    reservations: Mutex<HashMap<String, ReservationId>>,
}

impl SpendMirroredBudgetLedger {
    /// `budget`, mirrored into `spend` under `key`.
    pub fn new(budget: Arc<dyn BudgetLedger>, spend: Arc<dyn SpendLedger>, key: SpendKey) -> Self {
        Self { budget, spend, key, reservations: Mutex::default() }
    }

    async fn commit_spend(&self, claim: &str, micro_usd: u64) {
        let reservation = self.reservations.lock().await.remove(claim);
        let reservation = match reservation {
            Some(reservation) => reservation,
            None => match self.spend.reserve(&self.key, 0).await {
                Ok(reservation) => reservation,
                Err(error) => {
                    tracing::error!(budget.claim = %claim, error = %error, "spend ledger refused the budget charge's mirror");
                    return;
                }
            },
        };
        if let Err(error) = self.spend.commit(reservation, micro_usd).await {
            tracing::error!(budget.claim = %claim, error = %error, "spend ledger could not record the budget charge");
        }
    }
}

#[async_trait]
impl BudgetLedger for SpendMirroredBudgetLedger {
    async fn reserve(
        &self,
        path: &BudgetPath,
        claim: &str,
        worst_case_micro_usd: u64,
    ) -> Result<BudgetHold> {
        let mut reservations = self.reservations.lock().await;
        if reservations.contains_key(claim) || self.budget.hold(claim).await?.is_some() {
            return self.budget.reserve(path, claim, worst_case_micro_usd).await;
        }
        let reservation = self.spend.reserve(&self.key, worst_case_micro_usd).await?;
        match self.budget.reserve(path, claim, worst_case_micro_usd).await {
            Ok(hold) => {
                reservations.insert(claim.to_string(), reservation);
                Ok(hold)
            }
            Err(error) => {
                if let Err(release) = self.spend.release(reservation).await {
                    tracing::warn!(budget.claim = %claim, error = %release, "failed to release the spend mirror of a refused budget hold");
                }
                Err(error)
            }
        }
    }

    async fn charge(&self, hold: BudgetHold, charge: Charge) -> Result<()> {
        let claim = hold.claim.clone();
        let was_charged = self.budget.hold(&claim).await?.is_some_and(|stored| stored.is_charged());
        self.budget.charge(hold, charge).await?;
        if let (false, Charge::Known(micro_usd)) = (was_charged, charge) {
            self.commit_spend(&claim, micro_usd).await;
        }
        Ok(())
    }

    async fn reconcile(&self, statement: &Statement) -> Result<ReconcileReport> {
        let report = self.budget.reconcile(statement).await?;
        for settled in &report.settled {
            self.commit_spend(&settled.claim, settled.micro_usd).await;
        }
        Ok(report)
    }

    async fn hold(&self, claim: &str) -> Result<Option<BudgetHold>> {
        self.budget.hold(claim).await
    }

    async fn usage(&self, node: &BudgetPath, window: &BudgetWindow) -> Result<NodeUsage> {
        self.budget.usage(node, window).await
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use proptest::prelude::*;

    use super::*;
    use crate::conformance::{BudgetLedgerHarness, BudgetLedgerSetup};
    use crate::{InMemorySpendLedger, ManualClock, SpendLimits, SpendPeriod};

    struct InMemory;

    #[async_trait]
    impl BudgetLedgerHarness for InMemory {
        async fn open(&self, setup: BudgetLedgerSetup) -> Arc<dyn BudgetLedger> {
            Arc::new(
                InMemoryBudgetLedger::new(setup.ceilings)
                    .with_reservation_ttl(setup.reservation_ttl)
                    .with_clock(setup.clock),
            )
        }

        fn is_durable(&self) -> bool {
            false
        }
    }

    crate::budget_ledger_conformance_tests! {
        harness = InMemory,
    }

    fn path(segments: &[&str]) -> BudgetPath {
        BudgetPath::new(segments.iter().copied()).unwrap()
    }

    #[test]
    fn paths_refuse_empty_and_control_segments() {
        assert_eq!(BudgetPath::new(Vec::<String>::new()).unwrap_err().code, "budget.invalid_path");
        assert!(BudgetPath::new(["a", ""]).is_err());
        assert!(BudgetPath::new(["a", "b\u{1f}c"]).is_err());
        let json = serde_json::to_value(path(&["suave", "slot-01"])).unwrap();
        assert_eq!(json, serde_json::json!(["suave", "slot-01"]));
        assert!(serde_json::from_value::<BudgetPath>(serde_json::json!([])).is_err());
        assert_eq!(
            path(&["a", "b", "c"]).nodes().collect::<Vec<_>>(),
            vec![path(&["a"]), path(&["a", "b"]), path(&["a", "b", "c"])]
        );
        assert!(!path(&["a", "bc"]).storage_key().starts_with(&path(&["a", "b"]).storage_key()));
    }

    /// Suave Art bills in Nairobi months: the window turns at 21:00 UTC on the last day.
    #[test]
    fn calendar_windows_follow_their_time_zone() {
        let at = Utc.with_ymd_and_hms(2026, 10, 31, 21, 30, 0).unwrap();
        assert_eq!(
            BudgetWindow::month_in("Africa/Nairobi").start(at).unwrap(),
            Some(Utc.with_ymd_and_hms(2026, 10, 31, 21, 0, 0).unwrap())
        );
        assert_eq!(
            BudgetWindow::day_in("UTC").start(at).unwrap(),
            Some(Utc.with_ymd_and_hms(2026, 10, 31, 0, 0, 0).unwrap())
        );
        assert_eq!(
            BudgetWindow::day_in("Mars/Olympus").start(at).unwrap_err().code,
            "budget.time_zone"
        );
    }

    #[test]
    fn the_worst_case_counts_every_retry_and_rounds_up() {
        assert_eq!(worst_case_micro_usd(1, 0, 1, 0, 0), 1);
        assert_eq!(worst_case_micro_usd(0, 1_000_000, 0, 10_000_000, 1), 20_000_000);
        assert_eq!(
            worst_case_micro_usd(u64::MAX, u64::MAX, u64::MAX, u64::MAX, u32::MAX),
            u64::MAX
        );
    }

    #[tokio::test]
    async fn a_mirrored_ledger_holds_and_commits_in_the_spend_ledger() {
        let spend = Arc::new(InMemorySpendLedger::new(
            SpendLimits::new().limit(SpendKey::org("suave"), 100_000),
        ));
        let ledger = SpendMirroredBudgetLedger::new(
            Arc::new(InMemoryBudgetLedger::default()),
            spend.clone(),
            SpendKey::org("suave").with_vendor("openai"),
        );
        let slot = path(&["suave", "series-1", "slot-01"]);
        let hold = ledger.reserve(&slot, "slot-01", 90_000).await.unwrap();
        let refused = path(&["suave", "series-1", "slot-02"]);
        let refused = ledger.reserve(&refused, "slot-02", 20_000).await.unwrap_err();
        assert_eq!(refused.code, crate::SPEND_LIMIT_EXCEEDED_CODE);
        assert_eq!(ledger.hold("slot-02").await.unwrap(), None, "a spend refusal holds nothing");

        assert_eq!(ledger.reserve(&slot, "slot-01", 90_000).await.unwrap(), hold);
        ledger.charge(hold.clone(), Charge::Known(41_250)).await.unwrap();
        ledger.charge(hold, Charge::Known(41_250)).await.unwrap();
        let spent = spend.spent(&SpendKey::org("suave"), SpendPeriod::Lifetime).await.unwrap();
        assert_eq!(spent, 41_250, "a replayed charge commits once");

        let uncertain = path(&["suave", "series-1", "slot-03"]);
        let uncertain = ledger.reserve(&uncertain, "slot-03", 30_000).await.unwrap();
        ledger.charge(uncertain, Charge::Uncertain).await.unwrap();
        let report = ledger
            .reconcile(&Statement::new(vec![StatementLine::for_claim("slot-03", 12_000)]))
            .await
            .unwrap();
        assert_eq!(
            report.settled,
            vec![SettledHold { claim: "slot-03".into(), micro_usd: 12_000 }]
        );
        let spent = spend.spent(&SpendKey::org("suave"), SpendPeriod::Lifetime).await.unwrap();
        assert_eq!(spent, 53_250);
    }

    /// One reservation of the property test: a slot, its claim and its worst case.
    #[derive(Debug, Clone)]
    struct Reservation {
        batch: usize,
        slot: usize,
        amount: u64,
        known: Option<u64>,
    }

    fn reservation() -> impl Strategy<Value = Reservation> {
        (0..3usize, 0..6usize, 1..400u64, proptest::option::of(0..400u64))
            .prop_map(|(batch, slot, amount, known)| Reservation { batch, slot, amount, known })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        /// Concurrent reservations never take a node past its ceiling, and a claim replayed
        /// any number of times is held and charged once.
        #[test]
        fn concurrent_reservations_never_exceed_any_node(
            reservations in proptest::collection::vec(reservation(), 1..40),
            programme_max in 200..2_000u64,
            batch_max in 100..1_000u64,
        ) {
            let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(4).build().unwrap();
            runtime.block_on(async move {
                let programme = path(&["suave"]);
                let batches: Vec<_> = (0..3).map(|b| programme.child(format!("batch-{b}")).unwrap()).collect();
                let ceilings = batches.iter().fold(
                    BudgetCeilings::new().ceiling(programme.clone(), programme_max),
                    |ceilings, batch| ceilings.ceiling(batch.clone(), batch_max),
                );
                let clock = ManualClock::new(Utc.with_ymd_and_hms(2026, 10, 15, 12, 0, 0).unwrap());
                let ledger = Arc::new(InMemoryBudgetLedger::new(ceilings).with_clock(Arc::new(clock)));
                let tasks: Vec<_> = reservations
                    .iter()
                    .cloned()
                    .map(|r| {
                        let ledger = ledger.clone();
                        let slot = batches[r.batch].child(format!("slot-{}", r.slot)).unwrap();
                        tokio::spawn(async move {
                            let claim = slot.to_string();
                            let Ok(hold) = ledger.reserve(&slot, &claim, r.amount).await else {
                                return;
                            };
                            if let Some(known) = r.known {
                                // A replayed claim charged at another amount is refused.
                                let held = hold.amount_micro_usd;
                                let _ = ledger.charge(hold, Charge::Known(known.min(held))).await;
                            }
                        })
                    })
                    .collect();
                for task in tasks {
                    task.await.unwrap();
                }
                let usage = ledger.usage(&programme, &BudgetWindow::Lifetime).await.unwrap();
                assert!(usage.total() <= programme_max, "{usage:?} > {programme_max}");
                for batch in &batches {
                    let usage = ledger.usage(batch, &BudgetWindow::Lifetime).await.unwrap();
                    assert!(usage.total() <= batch_max, "{batch}: {usage:?} > {batch_max}");
                }
                // Every claim is one hold, charged at most once and never past what it held.
                let holds = ledger.holds.lock().await;
                for hold in holds.values() {
                    let counted = hold.counted(None, Utc.with_ymd_and_hms(2026, 10, 15, 12, 0, 0).unwrap());
                    assert!(counted <= hold.amount_micro_usd, "{hold:?}");
                }
            });
        }
    }
}
