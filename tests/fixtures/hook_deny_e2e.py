"""PreToolUse hook fixture: deny one tool and record the payload it received.

Used by `tests/hook_deny_e2e.rs`, which drives the real `codeness` binary with a
temp project whose `settings.json` declares both a `permissions.ask` rule and
this hook. The hook's job is only to answer `deny` with a fixed, recognisable
`permissionDecisionReason`; the test asserts that reason - not the settings ask
prompt - is what reaches the model, and that the tool never ran.

argv: <payload-log-path>
stdin: the CLI's hook payload JSON (one object).
stdout: one decision document, legacy `hookSpecificOutput` shape.

Everything the hook saw is appended to the log path as one JSON object per line,
so the test can prove the hook actually fired for the expected tool rather than
inferring it from the decision alone.
"""
import json
import sys

DENY_REASON = "L4 PreToolUse deny: writes are blocked by policy"

log_path = sys.argv[1] if len(sys.argv) > 1 else None
payload = json.loads(sys.stdin.read() or "{}")

if log_path:
    with open(log_path, "a", encoding="utf-8") as handle:
        handle.write(json.dumps(payload) + "\n")

sys.stdout.write(
    json.dumps(
        {
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": DENY_REASON,
            }
        }
    )
    + "\n"
)
sys.stdout.flush()
