//! The commits that some branches have and others do not.

use std::collections::{HashMap, HashSet};

use crate::error::Result;
use crate::git::{self, Git, Oid, Place};

#[derive(Debug, Default)]
pub(crate) struct Graph {
    parents: HashMap<Oid, Vec<Oid>>,
}

impl Graph {
    /// Reads every commit that the tips lead to and `without` do not. `others`
    /// are arguments that name more commits to leave out.
    pub(crate) fn read(
        place: Place,
        tips: &[Oid],
        without: &[&Oid],
        others: &[&str],
    ) -> Result<Self> {
        if tips.is_empty() {
            return Ok(Self::default());
        }
        let mut input = git::listed(tips);
        for oid in without {
            input.push('^');
            input.push_str(oid.as_str());
            input.push('\n');
        }
        let answer = Git::new(place, "rev-list")
            .args(["--parents", "--stdin"])
            .args(others)
            .input(input)
            .run()?;
        let commit = |line: &[u8]| {
            let mut oids = line.split(|byte| *byte == b' ').filter_map(Oid::parse);
            Some((oids.next()?, oids.collect()))
        };
        Ok(Self {
            parents: git::lines(&answer).filter_map(commit).collect(),
        })
    }

    pub(crate) fn contains(&self, oid: &Oid) -> bool {
        self.parents.contains_key(oid)
    }

    /// How many of the commits a tip leads to.
    pub(crate) fn count(&self, tip: &Oid) -> u64 {
        self.below(tip).0.len() as u64
    }

    /// The commits at which the work of a tip leaves what was left out.
    pub(crate) fn forks<'a>(&'a self, tip: &'a Oid) -> HashSet<&'a Oid> {
        self.below(tip).1
    }

    fn below<'a>(&'a self, tip: &'a Oid) -> (HashSet<&'a Oid>, HashSet<&'a Oid>) {
        let mut inside = HashSet::new();
        let mut outside = HashSet::new();
        let mut waiting = vec![tip];
        while let Some(oid) = waiting.pop() {
            match self.parents.get(oid) {
                Some(parents) if inside.insert(oid) => waiting.extend(parents),
                Some(_) => {}
                None => _ = outside.insert(oid),
            }
        }
        (inside, outside)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_and_finds_the_fork() {
        let oid = |letter: &str| Oid::parse(letter.repeat(40).as_bytes()).unwrap();
        let (base, one, two, tip) = (oid("a"), oid("b"), oid("c"), oid("d"));
        let graph = Graph {
            parents: HashMap::from([
                (tip.clone(), vec![one.clone(), two.clone()]),
                (one.clone(), vec![base.clone()]),
                (two.clone(), vec![one.clone()]),
            ]),
        };
        assert_eq!(graph.count(&tip), 3);
        assert_eq!(graph.count(&one), 1);
        assert_eq!(graph.count(&base), 0);
        assert_eq!(graph.forks(&tip), HashSet::from([&base]));
        assert!(graph.contains(&two) && !graph.contains(&base));
    }
}
