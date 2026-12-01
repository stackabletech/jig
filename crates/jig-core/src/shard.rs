//! `--shard i/n`: the part of a run one of n invocations takes, so CI can spread one run over n
//! clusters, each job passing the same flags and its own `i`.
//!
//! The unit is a combination, not a case: one case often holds most of a suite's combinations, and
//! a shard per case would leave that case on one cluster. The combinations are dealt round-robin
//! in the order the run plans them, cases by name and each case's combinations in expansion order,
//! so the shards differ in size by at most one and every job computes the same split from the same
//! checkout and flags. A combination's `--repeat` attempts stay together in its shard.
//!
//! The split depends on the whole plan, so adding a case or a dimension value moves combinations
//! between shards. That only matters across runs, never between the jobs of one.
use crate::plan::Plan;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shard {
    /// From 1.
    index: usize,
    count: usize,
}

impl Shard {
    /// Reads `i/n`, with `1 <= i <= n`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let malformed =
            || format!("--shard takes i/n, such as 2/4 for the second of four, got {text:?}");
        let (index, count) = text.split_once('/').ok_or_else(malformed)?;
        let index: usize = index.trim().parse().map_err(|_| malformed())?;
        let count: usize = count.trim().parse().map_err(|_| malformed())?;
        if count == 0 {
            return Err(format!(
                "--shard {text}: there has to be at least one shard"
            ));
        }
        if index == 0 || index > count {
            return Err(format!(
                "--shard {text}: shards are numbered from 1 to {count}"
            ));
        }
        Ok(Self { index, count })
    }

    /// The combinations of `plan` this shard runs, in the plan's order. A case none of whose
    /// combinations falls to this shard is left out.
    pub fn select(self, plan: &Plan) -> Plan {
        let mut position = 0;
        let mut cases = Vec::new();
        for case in &plan.cases {
            let mut kept = case.clone();
            kept.combinations.clear();
            for combination in &case.combinations {
                if position % self.count == self.index - 1 {
                    kept.combinations.push(combination.clone());
                }
                position += 1;
            }
            if !kept.combinations.is_empty() {
                cases.push(kept);
            }
        }
        Plan { cases }
    }
}

impl std::fmt::Display for Shard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.index, self.count)
    }
}
