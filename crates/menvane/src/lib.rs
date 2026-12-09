#![allow(
    clippy::manual_checked_ops,
    clippy::needless_borrows_for_generic_args,
    clippy::collapsible_if,
    clippy::identity_op,
    clippy::type_complexity,
    clippy::chunks_exact_to_as_chunks
)]
pub mod activity;
pub mod capture;
pub mod config;
pub mod daemon;
pub mod delivery;
pub mod hook;
pub mod import;
pub mod live;
pub mod mcp;
pub mod paths;
pub mod pipeline;
pub mod protocol;
pub mod search;
pub mod settings;
pub mod stages;
pub mod turn_view;
pub mod web;
