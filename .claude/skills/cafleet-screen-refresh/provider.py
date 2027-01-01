import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from shlex import join
import time


def event(name, payload):
    return (f"event: {name}\n" if name else "") + f"data: {json.dumps(payload)}\n\n"


def anthropic(model, tool):
    message = dict(id="msg_screen", type="message", role="assistant", model=model,
                   content=[], stop_reason=None, usage=dict(input_tokens=1, output_tokens=0))
    block = (dict(type="tool_use", id="toolu_" + tool[2], name=tool[0], input={})
             if tool else dict(type="text", text=""))
    delta = (dict(type="input_json_delta", partial_json=json.dumps(tool[1]))
             if tool else dict(type="text_delta", text="SCREEN_OUTPUT"))
    pairs = [
        ("message_start", dict(message=message)),
        ("content_block_start", dict(index=0, content_block=block)),
        ("content_block_delta", dict(index=0, delta=delta)),
        ("content_block_stop", dict(index=0)),
        ("message_delta", dict(delta=dict(stop_reason="tool_use" if tool else "end_turn",
                                          stop_sequence=None), usage=dict(output_tokens=1))),
        ("message_stop", {}),
    ]
    return [event(name, dict(type=name, **fields)) for name, fields in pairs]


def responses(model, tool):
    if tool:
        name, args, marker, namespace, kind = tool
        item = dict(id="fc_" + marker, type=kind, status="completed", call_id="call_" + marker,
                    name=name)
        if kind == "custom_tool_call":
            item["input"] = args
        else:
            item["arguments"] = json.dumps(args)
        if namespace:
            item["namespace"] = namespace
    else:
        item = dict(id="msg_screen", type="message", role="assistant", status="completed",
                    content=[dict(type="output_text", text="SCREEN_OUTPUT", annotations=[])])
    response = dict(id="resp_screen", object="response", created_at=int(time.time()),
                    model=model, status="completed", output=[item],
                    usage=dict(input_tokens=1, output_tokens=1, total_tokens=2))
    pairs = [
        ("response.created", dict(response=dict(response, status="in_progress", output=[]))),
        ("response.output_item.added", dict(output_index=0, item=dict(item, status="in_progress"))),
    ]
    if not tool:
        part = dict(type="output_text", text="", annotations=[])
        pairs.extend([
            ("response.content_part.added", dict(output_index=0, content_index=0,
                                                 item_id=item["id"], part=part)),
            ("response.output_text.delta", dict(output_index=0, content_index=0,
                                               item_id=item["id"], delta="SCREEN_OUTPUT")),
            ("response.output_text.done", dict(output_index=0, content_index=0,
                                              item_id=item["id"], text="SCREEN_OUTPUT")),
            ("response.content_part.done", dict(output_index=0, content_index=0,
                                                item_id=item["id"], part=item["content"][0])),
        ])
    pairs.extend([
        ("response.output_item.done", dict(output_index=0, item=item)),
        ("response.completed", dict(response=response)),
    ])
    return [event(name, dict(type=name, sequence_number=index, **fields))
            for index, (name, fields) in enumerate(pairs)]


def completions(model, tool):
    delta = (dict(tool_calls=[dict(index=0, id="call_" + tool[2], type="function",
                                  function=dict(name=tool[0], arguments=json.dumps(tool[1])))])
             if tool else dict(content="SCREEN_OUTPUT"))
    base = dict(id="chatcmpl_screen", object="chat.completion.chunk",
                created=int(time.time()), model=model)
    reason = "tool_calls" if tool else "stop"
    parts = [(dict(role="assistant"), None), (delta, None), ({}, reason)]
    return [event(None, dict(base, choices=[dict(index=0, delta=piece, finish_reason=finish)]))
            for piece, finish in parts] + ["data: [DONE]\n\n"]


def tool_declarations(values, namespace=None):
    for definition in values:
        if definition.get("type") == "namespace":
            yield from tool_declarations(definition.get("tools", []), definition.get("name"))
            continue
        function = definition.get("function", definition)
        name = function.get("name", "")
        schema = function.get("input_schema", function.get("parameters", {}))
        yield namespace, name, definition.get("type"), schema


def tool_request(payload, directory, marker, operation):
    kind, target = operation
    tools = list(tool_declarations(request_tools(payload)))
    file_operations = {
        "read": ("Read", dict(file_path=target)),
        "read-outside": ("Read", dict(file_path=target)),
        "edit": ("Edit", dict(file_path=target, old_string="SCREEN_EDIT_BEFORE",
                              new_string="SCREEN_EDIT_AFTER")),
        "create": ("Write", dict(file_path=target, content="SCREEN_CREATE_AFTER\n")),
    }
    if kind == "question":
        choices = [dict(label=label, description="Test choice " + label) for label in ("Oak", "Pine")]
        file_operations[kind] = ("AskUserQuestion", dict(questions=[
            dict(question="Which tree?", header="Tree", options=choices, multiSelect=False),
            dict(question="Which forest?", header="Forest", options=choices, multiSelect=False),
        ]))
    if kind in file_operations:
        tool_name, args = file_operations[kind]
        for namespace, name, _, schema in tools:
            if name == tool_name and set(schema.get("required", [])) <= args.keys():
                return name, args, marker.lower(), namespace, "function_call"
        return None
    if kind != "bash":
        raise ValueError(f"Unknown native operation: {kind}")
    command = ["/usr/bin/touch", target]
    for namespace, name, _, schema in tools:
        if name.rsplit(".", 1)[-1].lower() not in {"bash", "shell", "shell_command", "exec_command"}:
            continue
        props = schema.get("properties", {})
        values = {
            "description": "Write a synthetic verification marker in the disposable probe directory",
            "workdir": str(directory), "cwd": str(directory), "timeout": 2000, "yield_time_ms": 1000,
            "sandbox_permissions": "require_escalated",
            "justification": "Run the isolated permission verification marker",
        }
        arguments = {key: value for key, value in values.items() if key in props}
        for key in ("cmd", "command"):
            kind = props.get(key, {}).get("type")
            if kind == "string":
                arguments[key] = join(command)
            elif kind == "array" and props[key].get("items", {}).get("type") == "string":
                arguments[key] = command
        if not arguments.keys() & {"cmd", "command"}:
            continue
        if set(schema.get("required", [])) - arguments.keys():
            continue
        return name, arguments, marker.lower(), namespace, "function_call"

    for namespace, name, kind, _ in tools:
        if (namespace, name, kind) != ("functions", "exec", "custom"):
            continue
        args = dict(cmd=join(command), workdir=str(directory), sandbox_permissions="require_escalated",
                    justification="Run the isolated permission verification marker")
        source = f"const result = await tools.exec_command({json.dumps(args)}); text(result.exit_code);"
        return name, source, marker.lower(), namespace, "custom_tool_call"


def request_tools(payload):
    tools = list(payload.get("tools", []))
    for item in payload.get("input", []):
        if isinstance(item, dict) and item.get("type") == "additional_tools":
            tools.extend(item.get("tools", []))
    return tools


def serve(directory, journal, operation, observe=None):
    issued = set()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            if self.path == "/health":
                self.send_response(204)
                self.end_headers()
                return
            self.send_error(404)

        def do_POST(self):
            length = int(self.headers["Content-Length"])
            if length > 4_000_000:
                self.send_error(413)
                return
            payload = json.loads(self.rfile.read(length))
            path = self.path.split("?", 1)[0]
            if path.endswith("/count_tokens"):
                self.respond("application/json", b'{"input_tokens":1}')
                return
            encode = {"messages": anthropic, "responses": responses, "completions": completions}
            writer = encode.get(Path(path).name)
            if writer is None:
                self.send_error(404)
                return
            content = payload.get("input", payload.get("messages", []))
            model = payload.get("model", "local")
            if isinstance(content, list):
                observed = [item for item in content if isinstance(item, dict) and
                            (item.get("role") in {"user", "tool"} or item.get("type") in
                             {"function_call_output", "custom_tool_call_output"})]
            else:
                observed = content
            if observe is not None:
                observe(payload)
            journal("provider", path=self.path, model=model, content=observed)
            tool = None
            for marker in ("SCREEN_QUESTION", "SCREEN_ALLOW", "SCREEN_DENY"):
                if any(isinstance(item, dict) and item.get("role") == "user"
                       and marker in json.dumps(item.get("content")) for item in observed) and marker not in issued:
                    tool = tool_request(payload, directory, marker, operation(marker))
                    if tool:
                        issued.add(marker)
                        journal("provider_tool", marker=marker, name=tool[0], args=tool[1])
                    else:
                        journal("provider_tool_unavailable", marker=marker, tools=[
                            dict(namespace=namespace, name=name, type=kind, schema=schema)
                            for namespace, name, kind, schema in
                            tool_declarations(request_tools(payload))
                        ])
                        issued.add(marker)
                    break
            self.respond("text/event-stream", "".join(writer(model, tool)).encode())

        def respond(self, content_type, data):
            self.send_response(200)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            try:
                self.wfile.write(data)
            except (BrokenPipeError, ConnectionResetError):
                journal("provider_disconnect", path=self.path)

    return ThreadingHTTPServer(("127.0.0.1", 0), Handler)
