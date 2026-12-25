//! Which variant runs when.

use tb_core::{Protocol, Slot, Variant};

use crate::session::PlannedRun;

/// Warmups first, then pairs in the order A B, B A, A B... so that slow drift, such as the machine
/// heating up, hits both variants equally.
pub fn plan(protocol: &Protocol, a: &Variant, b: Option<&Variant>) -> Vec<PlannedRun> {
    let mut slots = Vec::new();
    for pair in 0..protocol.warmup_runs + protocol.measured_runs {
        let warmup = pair < protocol.warmup_runs;
        let mut both = vec![(Slot::A, a)];
        both.extend(b.map(|b| (Slot::B, b)));
        if !warmup && (pair - protocol.warmup_runs) % 2 == 1 {
            both.reverse();
        }
        slots.extend(
            both.into_iter()
                .map(|(slot, variant)| (slot, variant, warmup)),
        );
    }
    slots
        .into_iter()
        .zip(0..)
        .map(|((slot, variant, warmup), order)| PlannedRun {
            order,
            slot,
            warmup,
            variant_id: variant.id.clone(),
            variant_name: variant.name.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tb_core::LaunchSpec;

    fn letters(plan: &[PlannedRun]) -> String {
        plan.iter()
            .map(|run| match (run.slot, run.warmup) {
                (Slot::A, true) => 'a',
                (Slot::B, true) => 'b',
                (Slot::A, false) => 'A',
                (Slot::B, false) => 'B',
            })
            .collect()
    }

    fn variant(name: &str) -> Variant {
        Variant::new(
            name,
            LaunchSpec::Command {
                line: name.into(),
                cwd: None,
            },
        )
    }

    #[test]
    fn default_protocol_is_a_warmup_each_then_abba() {
        let (a, b) = (variant("a"), variant("b"));
        let runs = plan(&Protocol::default(), &a, Some(&b));
        assert_eq!(letters(&runs), "abABBAABBAAB");
        assert!(runs.iter().zip(0..).all(|(run, i)| run.order == i));
    }

    #[test]
    fn a_single_variant_just_repeats() {
        let protocol = Protocol {
            measured_runs: 3,
            warmup_runs: 2,
            ..Protocol::default()
        };
        assert_eq!(letters(&plan(&protocol, &variant("a"), None)), "aaAAA");
    }
}
