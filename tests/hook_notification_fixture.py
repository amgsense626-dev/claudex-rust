"""Record a Notification hook payload for the notification wiring tests.

`hook_notification_wiring_fixture.rs` and the in-module `hooks::tests` /
`mcp::tests` cases spawn this file as the hook command; `argv[1]` is the log
path, and each invocation appends one JSON document per line so a test can
assert both the payload shape and how many hooks fired.
"""

import json
import sys

payload = json.load(sys.stdin)
with open(sys.argv[1], "a", encoding="utf-8") as output:
    output.write(json.dumps(payload, sort_keys=True) + "\n")
print("{}")
