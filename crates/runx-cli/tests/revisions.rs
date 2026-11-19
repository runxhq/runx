//! A person revises what they approve (`plans/0.12/contracts/control.md`
//! §5): the gate draws the message and offers its body to revise, the
//! answer revises it, and what executes is the revised message, admitted
//! again, never the one first asked.

use std::fs;
use std::path::Path;
use std::process::Output;

use crate::support::{temp_root, unsigned_runx_command_at};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// A mail connector whose process records each body it sends, gated on the
/// person's approval, its body theirs to revise.
const MAIL: &str = r#"schema: runx.connector.v1
name: fixture/mail
title: Fixture Mail
description: Send messages from one mailbox of a mail fixture.
auth:
  credentials:
    mailbox_key:
      kind: api_key
      fields:
        - {name: token, label: mailbox token}
      delivery: {env: MAIL_TOKEN}
      audience: ["*.mail.fixture.invalid"]
placements:
  local:
    auth: [credentials]
operations:
  message.send:
    description: Send one message to one recipient.
    verb: write
    scopes: [message.send]
    credentials: [mailbox_key]
    target:
      template: {"$argument": "/to"}
    approval: required
    presents:
      kind: message
      fields: {to: /to, body: /body}
    revisable: [body]
    result_fields: [message_ref, to]
    implementation:
      process:
        tool: mail.send
        readback:
          matches:
            - expected: {source: argument, path: to}
              observed: to
"#;

const TOOL: &str = r#"{
  "schema": "runx.tool.manifest.v1",
  "name": "mail.send",
  "version": "0.1.0",
  "description": "Send one message, or read a sent one back by its key.",
  "process": {"command": "sh", "args": ["./send.sh"]},
  "inputs": {
    "to": {"type": "string", "description": "The recipient."},
    "body": {"type": "string", "description": "The message."},
    "phase": {"type": "string", "description": "perform or readback."},
    "idempotency_key": {"type": "string", "description": "The key the message is sent with."},
    "acknowledgement": {"type": "object", "optional": true, "description": "What the send answered."}
  }
}
"#;

const SEND: &str = r#"#!/bin/sh
set -eu
mailbox="$RUNX_CWD/mail"
mkdir -p "$mailbox"
touch "$mailbox/sent"
key="$RUNX_INPUT_IDEMPOTENCY_KEY"
if [ "$RUNX_INPUT_PHASE" = readback ]; then
  printf '{"message_ref":"mail://%s","to":"%s"}\n' "$key" "$RUNX_INPUT_TO"
  exit 0
fi
printf '%s\n' "$RUNX_INPUT_BODY" >> "$mailbox/sent"
printf '{"message_ref":"mail://%s","to":"%s"}\n' "$key" "$RUNX_INPUT_TO"
"#;

const SKILL: &str = r"minimum_runx: 0.12.0
methods:
  send:
    inputs:
      to: {type: string}
      body: {type: string}
      key: {type: string}
    steps:
      - id: send
        operation: fixture/mail/message.send
        inputs: {to: $input.to, body: $input.body}
        idempotency_key: $input.key
";

fn project(root: &Path) -> TestResult {
    let tool = root.join("connectors/fixture/mail/tools/mail/send");
    fs::create_dir_all(&tool)?;
    fs::write(tool.join("manifest.json"), TOOL)?;
    fs::write(tool.join("send.sh"), SEND)?;
    fs::write(root.join("connectors/fixture/mail/connector.yaml"), MAIL)?;
    let skill = root.join("skills/greet");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: greet\ndescription: Sends one greeting.\n---\n# Greet\n\nSend it.\n",
    )?;
    fs::write(skill.join("run.yaml"), SKILL)?;
    Ok(())
}

fn json(output: &Output) -> TestResult<serde_json::Value> {
    serde_json::from_slice(&output.stdout).map_err(|error| {
        format!(
            "{error}: stdout={}\nstderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into()
    })
}

#[test]
fn a_person_revises_what_they_approve_and_the_revision_is_what_executes() -> TestResult {
    let root = temp_root("revise-approval");
    project(&root)?;
    fs::write(
        root.join("greet.json"),
        serde_json::json!({"to": "ann@example.test", "body": "Hi Ann, this is the first draft.", "key": "revise-1"})
            .to_string(),
    )?;
    let paused = json(
        &unsigned_runx_command_at(&root)
            .env("MAIL_TOKEN", "local-mailbox-token")
            .args(["skill", "skills/greet", "--inputs", "greet.json", "--json"])
            .output()?,
    )?;
    let request = &paused["requests"][0];
    // The request itself is kept in its artifact.
    let asked: serde_json::Value = serde_json::from_str(&fs::read_to_string(
        request["artifact"]["path"]
            .as_str()
            .ok_or("the request has an artifact")?,
    )?)?;
    let gate = &asked["gate"];
    // The gate draws the message from what executes, and offers its body.
    assert_eq!(
        gate["presented"]["content"],
        serde_json::json!({"kind": "message", "to": ["ann@example.test"], "body": "Hi Ann, this is the first draft."}),
        "{paused}"
    );
    assert_eq!(gate["revisable"], serde_json::json!(["body"]), "{gate}");

    let run_id = paused["run_id"].as_str().ok_or("the run has an id")?;
    let address = request["id"].as_str().ok_or("the request has an id")?;
    fs::write(
        root.join("answers.json"),
        serde_json::json!({"approvals": {address: {
            "request_digest": request["request_digest"],
            "approved": true,
            "revise": {"body": "Hi Ann, a shorter note."},
        }}})
        .to_string(),
    )?;
    let resumed = json(
        &unsigned_runx_command_at(&root)
            .env("MAIL_TOKEN", "local-mailbox-token")
            .args(["resume", run_id, "answers.json", "--json"])
            .output()?,
    )?;
    assert_eq!(resumed["status"], "sealed", "{resumed}");
    // What executed is the revision, and the first draft was never sent.
    assert_eq!(
        fs::read_to_string(root.join("mail/sent"))?,
        "Hi Ann, a shorter note.\n"
    );

    // A field the operation doesn't offer isn't revised.
    fs::write(
        root.join("greet.json"),
        serde_json::json!({"to": "ann@example.test", "body": "Hi again.", "key": "revise-2"})
            .to_string(),
    )?;
    let refused = |field: &str| -> TestResult<String> {
        let paused = json(
            &unsigned_runx_command_at(&root)
                .env("MAIL_TOKEN", "local-mailbox-token")
                .args(["skill", "skills/greet", "--inputs", "greet.json", "--json"])
                .output()?,
        )?;
        let request = &paused["requests"][0];
        fs::write(
            root.join("answers.json"),
            serde_json::json!({"approvals": {request["id"].as_str().unwrap_or_default(): {
                "request_digest": request["request_digest"],
                "approved": true,
                "revise": {field: "someone@else.test"},
            }}})
            .to_string(),
        )?;
        let output = unsigned_runx_command_at(&root)
            .env("MAIL_TOKEN", "local-mailbox-token")
            .args([
                "resume",
                paused["run_id"].as_str().unwrap_or_default(),
                "answers.json",
                "--json",
            ])
            .output()?;
        Ok(format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ))
    };
    let to = refused("to")?;
    assert!(to.contains("to can't be revised: it offers body"), "{to}");
    assert_eq!(
        fs::read_to_string(root.join("mail/sent"))?,
        "Hi Ann, a shorter note.\n",
        "nothing more was sent"
    );
    Ok(())
}
