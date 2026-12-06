"""JadeBox: a configurable, capability-sandboxed shell and virtual filesystem.

Quick start::

    import jadebox

    sb = jadebox.Sandbox({
        "resources": {"cpus": 2, "memory_mb": 256},
        "shell": {"commands": ["pack:coreutils", "pack:text"]},
    })
    print(sb.bash("echo hello | tr a-z A-Z")["stdout"])

Tools: ``bash``, ``read``, ``write``, ``edit``, ``delete`` (standard), ``status``
(always on), and ``web_search`` / ``web_fetch`` / ``http_request`` (enabled in the
config, implemented by you via ``tools={...}`` or :meth:`Sandbox.set_tool`).
"""

from ._jadebox import (  # noqa: F401
    CommandCtx,
    JadeBoxError,
    Sandbox,
    ToolError,
    __version__,
    builtin_commands,
    config_schema,
    validate_config,
)

__all__ = [
    "Sandbox",
    "CommandCtx",
    "ToolError",
    "JadeBoxError",
    "config_schema",
    "validate_config",
    "builtin_commands",
    "anthropic_tools",
    "openai_tools",
    "run_tool_calls",
]


def anthropic_tools(sandbox):
    """Tool definitions in the Anthropic Messages API shape."""
    return [
        {"name": t["name"], "description": t["description"], "input_schema": t["input_schema"]}
        for t in sandbox.tool_specs()
    ]


def openai_tools(sandbox):
    """Tool definitions in the OpenAI function-calling shape."""
    return [
        {
            "type": "function",
            "function": {"name": t["name"], "description": t["description"], "parameters": t["input_schema"]},
        }
        for t in sandbox.tool_specs()
    ]


def run_tool_calls(sandbox, calls):
    """Execute a list of ``{"name": ..., "input": {...}}`` tool calls in order.

    Returns one ``{"ok": bool, "output" | "error": ...}`` result per call; never raises
    for tool failures, so results can be fed straight back to a model.
    """
    return [sandbox.execute(c["name"], c.get("input") or c.get("arguments") or {}) for c in calls]
