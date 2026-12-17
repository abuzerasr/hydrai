//! Hydrai — many heads, one mind.
//!
//! A light, self-hosted hub that serves every AI provider through one key
//! system, in both OpenAI and Anthropic formats, with limits and fallback.

pub mod admin;
pub mod agents;
pub mod app;
pub mod auth;
pub mod blends;
pub mod channels;
pub mod code;
pub mod config;
pub mod connect;
pub mod crypto;
pub mod desks;
pub mod discover;
pub mod docker_helper;
pub mod door;
pub mod drafts;
pub mod error;
pub mod files;
pub mod formats;
pub mod helper;
pub mod helper_tg;
pub mod labels;
pub mod limits;
pub mod mcp;
pub mod model;
pub mod money;
pub mod money_api;
pub mod outlets;
pub mod outside;
pub mod plans;
pub mod projects;
pub mod proxy;
pub mod responses;
pub mod runner;
pub mod runner_login;
pub mod session;
pub mod sse;
pub mod store;
pub mod test_box;
pub mod tg_format;
pub mod ui;
pub mod wake;
pub mod workshop;
