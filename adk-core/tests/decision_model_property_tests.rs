//! Probability vectors normalise to 1 within `PROBABILITY_TOLERANCE` and keep their order, and
//! weights that make no distribution are refused.

use adk_core::{
    Answer, DECISION_INVALID_PROBABILITIES_CODE, PROBABILITY_TOLERANCE, normalize_probabilities,
};
use proptest::prelude::*;

/// Weights across the whole non-negative range, zero included.
fn weight() -> impl Strategy<Value = f64> {
    prop_oneof![Just(0.0), 0.0..1.0f64, 1.0..1.0e6f64, 1.0e6..f64::MAX]
}

fn assert_distribution(probabilities: &[f64], weights: &[f64]) -> Result<(), TestCaseError> {
    prop_assert_eq!(probabilities.len(), weights.len());
    let total: f64 = probabilities.iter().sum();
    prop_assert!((total - 1.0).abs() <= PROBABILITY_TOLERANCE, "sum {total} of {weights:?}");
    for (index, probability) in probabilities.iter().enumerate() {
        prop_assert!((0.0..=1.0).contains(probability), "entry {index} is {probability}");
        if weights[index] == 0.0 {
            prop_assert_eq!(*probability, 0.0);
        }
        for (other, other_weight) in weights.iter().enumerate() {
            if weights[index] < *other_weight {
                let other_probability = probabilities[other];
                prop_assert!(
                    *probability <= other_probability,
                    "a smaller weight got a larger probability: {probability} > {other_probability}"
                );
            }
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn normalised_weights_sum_to_one_in_order(weights in prop::collection::vec(weight(), 1..200)) {
        prop_assume!(weights.iter().any(|weight| *weight > 0.0));
        let probabilities = normalize_probabilities(weights.clone()).unwrap();
        assert_distribution(&probabilities, &weights)?;
    }

    #[test]
    fn choice_and_score_answers_are_normalised(weights in prop::collection::vec(weight(), 2..64)) {
        prop_assume!(weights.iter().any(|weight| *weight > 0.0));
        let answers =
            [Answer::choice(weights.clone()).unwrap(), Answer::score(weights.clone()).unwrap()];
        for answer in answers {
            let (Answer::Choice { probabilities, .. } | Answer::Score { probabilities, .. }) =
                &answer
            else {
                panic!("a choice or score answer: {answer:?}");
            };
            assert_distribution(probabilities, &weights)?;
            let largest = probabilities.iter().copied().fold(0.0, f64::max);
            prop_assert_eq!(answer.max_probability(), Some(largest));
        }
    }

    #[test]
    fn weights_that_make_no_distribution_are_refused(
        weights in prop::collection::vec(0.0..10.0f64, 0..20),
        bad in prop_oneof![
            Just(f64::NAN),
            Just(f64::INFINITY),
            Just(f64::NEG_INFINITY),
            -1.0e9..-1.0e-12f64,
        ],
        position in any::<prop::sample::Index>(),
    ) {
        let mut weights = weights;
        weights.insert(position.index(weights.len() + 1), bad);
        let error = normalize_probabilities(weights).unwrap_err();
        prop_assert_eq!(error.code, DECISION_INVALID_PROBABILITIES_CODE);
    }

    #[test]
    fn all_zero_weights_are_refused(count in 0usize..50) {
        let error = normalize_probabilities(vec![0.0; count]).unwrap_err();
        prop_assert_eq!(error.code, DECISION_INVALID_PROBABILITIES_CODE);
    }

    #[test]
    fn binary_probabilities_in_the_unit_interval_are_kept(p_true in 0.0..=1.0f64) {
        let answer = Answer::binary(p_true).unwrap();
        prop_assert_eq!(answer.max_probability(), Some(p_true.max(1.0 - p_true)));
    }

    #[test]
    fn binary_probabilities_outside_the_unit_interval_are_refused(
        p_true in prop_oneof![1.0 + 1.0e-5..1.0e9f64, -1.0e9..-1.0e-5f64],
    ) {
        let error = Answer::binary(p_true).unwrap_err();
        prop_assert_eq!(error.code, DECISION_INVALID_PROBABILITIES_CODE);
    }
}
