//! MCP server for a Seznam.cz mailbox: IMAP for reading and organizing,
//! SMTP for sending, served over streamable HTTP behind a static API key.

pub mod auth;
pub mod config;
pub mod imap;
pub mod smtp;
pub mod tags;
pub mod telemetry;
pub mod text;
pub mod tools;
pub mod utf7;
