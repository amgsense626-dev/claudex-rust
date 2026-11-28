"""Record local lifecycle hook payloads and emit deterministic fixture context."""
import json
import sys

payload = json.load(sys.stdin)
with open(sys.argv[1], "a", encoding="utf-8") as output:
    output.write(json.dumps(payload) + "\n")
event = payload.get("hook_event_name")
if event == "SubagentStart":
    print(json.dumps({"hookSpecificOutput": {"hookEventName": event, "additionalContext": "fixture-start-context"}}))
elif event == "SubagentStop":
    print(json.dumps({"decision": "approve"}))
else:
    print("{}")
