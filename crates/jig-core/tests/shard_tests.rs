use std::collections::BTreeSet;

use jig_core::{
    plan::{CasePlan, Combination, Plan},
    shard::Shard,
};
use rstest::rstest;

/// A plan shaped like a real suite: one case holding most of the combinations, as `smoke` does.
fn plan() -> Plan {
    let case = |name: &str, combinations: usize| CasePlan {
        name: name.to_string(),
        combinations: (0..combinations)
            .map(|n| Combination {
                dimensions: vec![("v".to_string(), n.to_string())],
                is_default: n == 0,
            })
            .collect(),
    };
    Plan {
        cases: vec![
            case("cluster-operation", 1),
            case("kerberos", 4),
            case("logging", 2),
            case("smoke", 32),
            case("topology-provider", 1),
        ],
    }
}

fn units(plan: &Plan) -> Vec<(String, String)> {
    plan.cases
        .iter()
        .flat_map(|case| {
            case.combinations
                .iter()
                .map(|combination| (case.name.clone(), combination.label()))
        })
        .collect()
}

#[rstest]
#[case(1)]
#[case(2)]
#[case(3)]
#[case(4)]
#[case(7)]
#[case(40)]
#[case(41)]
fn the_shards_are_disjoint_and_together_are_the_whole_run(#[case] count: usize) {
    let whole = plan();
    let all = units(&whole);
    let mut seen = BTreeSet::new();
    let mut sizes = Vec::new();
    for index in 1..=count {
        let shard = Shard::parse(&format!("{index}/{count}")).unwrap();
        let part = units(&shard.select(&whole));
        sizes.push(part.len());
        for unit in part {
            assert!(
                seen.insert(unit.clone()),
                "{unit:?} is in two shards of {count}"
            );
        }
    }
    assert_eq!(seen, all.into_iter().collect::<BTreeSet<_>>());
    // Round-robin, so no shard has more than one combination over another.
    assert!(
        sizes.iter().max().unwrap() - sizes.iter().min().unwrap() <= 1,
        "{sizes:?}"
    );
}

#[test]
fn a_shard_keeps_the_plan_order_and_drops_cases_it_has_nothing_of() {
    let part = Shard::parse("2/4").unwrap().select(&plan());
    let names: Vec<&str> = part.cases.iter().map(|case| case.name.as_str()).collect();
    // Position 1 is kerberos v=0, 5 is logging v=0, and 9, 13, ... 37 are smoke.
    assert_eq!(names, ["kerberos", "logging", "smoke"]);
    assert_eq!(part.cases[0].combinations[0].label(), "v=0");
    assert_eq!(part.cases[1].combinations[0].label(), "v=0");
    assert_eq!(part.combination_count(), 10);
}

#[test]
fn the_same_plan_splits_the_same_way_every_time() {
    let first = units(&Shard::parse("3/5").unwrap().select(&plan()));
    for _ in 0..10 {
        assert_eq!(units(&Shard::parse("3/5").unwrap().select(&plan())), first);
    }
}

#[test]
fn a_shard_past_the_last_combination_is_empty() {
    let part = Shard::parse("41/41").unwrap().select(&plan());
    assert!(part.cases.is_empty());
}

#[test]
fn includes_names_a_combination_of_the_shard_only() {
    let part = Shard::parse("2/4").unwrap().select(&plan());
    let v = |n: &str| vec![("v".to_string(), n.to_string())];
    assert!(part.includes("kerberos", &v("0")));
    assert!(!part.includes("kerberos", &v("1")));
    assert!(!part.includes("cluster-operation", &v("0")));
}

#[rstest]
#[case("1/1", "1/1")]
#[case("2/4", "2/4")]
#[case(" 2 / 4 ", "2/4")]
fn a_shard_reads_and_prints_as_i_of_n(#[case] text: &str, #[case] shown: &str) {
    assert_eq!(Shard::parse(text).unwrap().to_string(), shown);
}

#[rstest]
#[case("0/4", "numbered from 1 to 4")]
#[case("5/4", "numbered from 1 to 4")]
#[case("1/0", "at least one shard")]
#[case("2", "takes i/n")]
#[case("-1/4", "takes i/n")]
#[case("1/4/2", "takes i/n")]
#[case("", "takes i/n")]
fn a_malformed_shard_is_refused(#[case] text: &str, #[case] says: &str) {
    let error = Shard::parse(text).unwrap_err();
    assert!(error.contains(says), "{error}");
}
