//! The rule every native decision backend reads a reported probability vector by, so OpenAI,
//! Gemini and System One answer the same reply the same way.
//!
//! | Reply | Result |
//! |---|---|
//! | One probability per option or level, summing to 1 within [`REPORTED_MASS_TOLERANCE`] | The vector, which the `Answer` constructor normalises |
//! | A probability for something that is not an option or level | Not readable |
//! | Two probabilities for one option or level | Not readable |
//! | An option or level with no probability | Not readable |
//! | Probabilities that sum to less or more than 1 beyond the tolerance | Not readable |
//!
//! A reply that is not readable leaves its question `Unavailable`: renormalising a partial or
//! inflated vector would report a certainty the provider never gave.
//!
//! An error after a call that may have been billed carries the call's receipt under
//! `details.metadata["receipts"]` ([`with_receipt`]), as `DecisionTurn` errors do.

use adk_core::{AdkError, DECISION_TURN_RECEIPTS_KEY, PROBABILITY_TOLERANCE, Receipt};

/// How far from 1 the probabilities a provider reports for one answer may sum. It absorbs a
/// provider that rounds each entry, and normalising within it moves no probability by more
/// than one percent of its value.
pub(crate) const REPORTED_MASS_TOLERANCE: f64 = 0.01;

/// The probabilities a provider reported for one question's options or levels, by index.
pub(crate) struct ReportedProbabilities {
    weights: Vec<Option<f64>>,
}

impl ReportedProbabilities {
    /// Collects the probabilities of a question with `len` options or levels.
    pub(crate) fn new(len: usize) -> Self {
        Self { weights: vec![None; len] }
    }

    /// Records `probability` for the option or level at `index`, which the reply named `key`.
    ///
    /// # Errors
    ///
    /// The reason, when `index` is out of range or already has a probability.
    pub(crate) fn set(
        &mut self,
        index: usize,
        probability: f64,
        key: &str,
    ) -> std::result::Result<(), String> {
        match self.weights.get_mut(index) {
            Some(slot @ None) => {
                *slot = Some(probability);
                Ok(())
            }
            Some(Some(_)) => Err(format!("the answer gives `{key}` a probability twice")),
            None => {
                Err(format!("the answer gives a probability for `{key}`, which is not offered"))
            }
        }
    }

    /// The probabilities in option or level order, as reported, for `Answer::choice` or
    /// `Answer::score` to normalise.
    ///
    /// # Errors
    ///
    /// The reason, when an option or level has no probability or the probabilities sum to more
    /// than [`REPORTED_MASS_TOLERANCE`] away from 1.
    pub(crate) fn finish(self) -> std::result::Result<Vec<f64>, String> {
        let mut weights = Vec::with_capacity(self.weights.len());
        for (index, weight) in self.weights.into_iter().enumerate() {
            let weight = weight.ok_or_else(|| {
                format!(
                    "the answer gives no probability for option or level {index}; a partial \
                     distribution is not renormalised"
                )
            })?;
            weights.push(weight);
        }
        let mass: f64 = weights.iter().sum();
        // The core tolerance absorbs the float error of summing entries rounded to the limit.
        if !mass.is_finite() || (mass - 1.0).abs() > REPORTED_MASS_TOLERANCE + PROBABILITY_TOLERANCE
        {
            return Err(format!(
                "the answer's probabilities sum to {mass}, not 1; a distribution that far off is \
                 not renormalised"
            ));
        }
        Ok(weights)
    }
}

/// `error` with `receipt` under `details.metadata["receipts"]`, for an error after a call that
/// may have been billed.
pub(crate) fn with_receipt(mut error: AdkError, receipt: &Receipt) -> AdkError {
    if let Ok(receipt) = serde_json::to_value(receipt) {
        error.details.metadata.insert(
            DECISION_TURN_RECEIPTS_KEY.to_string(),
            serde_json::Value::Array(vec![receipt]),
        );
    }
    error
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(entries: &[(usize, f64)], len: usize) -> std::result::Result<Vec<f64>, String> {
        let mut reported = ReportedProbabilities::new(len);
        for (index, probability) in entries {
            reported.set(*index, *probability, &index.to_string())?;
        }
        reported.finish()
    }

    #[test]
    fn a_complete_distribution_is_read_in_order() {
        assert_eq!(read(&[(1, 0.75), (0, 0.25)], 2), Ok(vec![0.25, 0.75]));
        assert!(adk_core::Answer::choice(read(&[(0, 0.5), (1, 0.49)], 2).unwrap()).is_ok());
        // Two-decimal rounding stays readable.
        assert!(read(&[(0, 0.33), (1, 0.33), (2, 0.33)], 3).is_ok());
    }

    #[test]
    fn missing_unknown_repeated_and_partial_entries_are_not_read() {
        for (entries, len) in [
            (vec![(0, 0.3), (1, 0.2)], 3),
            (vec![(0, 0.5)], 3),
            (vec![(0, 0.5), (3, 0.5)], 3),
            (vec![(0, 0.5), (0, 0.5)], 2),
            (vec![(0, 0.3), (1, 0.2)], 2),
            (vec![(0, 0.9), (1, 0.9)], 2),
            (vec![(0, f64::NAN), (1, 1.0)], 2),
        ] {
            assert!(read(&entries, len).is_err(), "{entries:?} over {len}");
        }
    }
}
