// Fuzz target for `looks_like_command_attempt` / `parse_comment_command`.
//
// PR comment bodies are attacker-controlled. Asserts:
//   * neither function panics on arbitrary (UTF-8) input, including multi-byte
//     characters whose lowercase form differs in byte length;
//   * consistency: anything `parse_comment_command` recognises as a command is
//     also reported as an attempt by `looks_like_command_attempt`.
//
// Run via:
//   cargo +nightly fuzz run fuzz_looks_like_command_attempt -- -max_total_time=60
#![no_main]

use libfuzzer_sys::fuzz_target;
use release_regent_core::comment_command_processor::{
    looks_like_command_attempt, parse_comment_command, CommentCommand,
};

fuzz_target!(|data: &[u8]| {
    let s = String::from_utf8_lossy(data);

    let attempt = looks_like_command_attempt(&s);
    let cmd = parse_comment_command(&s);

    if !matches!(cmd, CommentCommand::Unknown) {
        assert!(attempt, "recognised command not flagged as attempt: {s:?}");
    }
});
