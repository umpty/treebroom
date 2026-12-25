//! Finds git worktrees and branches that are done, and removes them without losing work.
#![forbid(unsafe_code)]

mod archive;
mod build;
mod clean;
pub mod cli;
mod discover;
mod error;
mod examine;
mod git;
mod graph;
mod measure;
mod merged;
mod parallel;
mod processes;
mod reflog;
mod report;
mod repository;
mod signal;
mod survey;
mod text;
mod verdict;
