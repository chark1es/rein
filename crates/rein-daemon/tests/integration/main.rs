//! Most of the daemon's integration tests, built as one program.
//!
//! Every file directly under `tests/` is its own crate that links the whole
//! daemon again, so a new test file belongs here as a module. Run one with
//! `cargo test -p rein-daemon --test integration schedules::`.
//!
//! `cargo test` runs these in one process. A test that changes process-wide
//! state stays a program of its own: `daemon` (changes `PATH`),
//! `secret_requests` (captures every log line) and `terminal` (sets the shell
//! launcher; Windows CI also builds it alone). `tls_provider` is the exception:
//! it installs the TLS provider every daemon installs, and no test needs it unset.

mod antigravity_threads;
mod app_appearance;
mod blobs;
mod compaction;
mod connect_reliability;
mod connect_timing;
mod e2e_claude;
mod e2e_mcp;
mod e2e_remote_subagents;
mod e2e_subagents;
mod e2e_worktrees;
mod fs;
mod generic_acp_threads;
mod git_diff;
mod guest;
mod home_widgets;
mod import;
mod instructions;
mod local_servers;
mod mcp;
mod mcp_peering;
mod mcp_server;
mod memory;
mod network_access;
mod provider_switch;
mod relay_ci;
mod relay_status;
mod remote;
mod restart_watch;
mod resume_gone;
mod rewind;
mod schedules;
mod secure;
mod skills;
mod support;
mod tls_provider;
mod workflows;
