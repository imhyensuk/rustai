"""The `rustai` command."""

import argparse
import signal

from . import __version__

SETUP = """\
to add it to an app that takes MCP servers (LM Studio, Claude Desktop, ...):

  {
    "mcpServers": {
      "rustai": {"command": "uvx", "args": ["rustai", "mcp"]}
    }
  }

in Claude Code:

  claude mcp add rustai -- uvx rustai mcp
"""


def main(argv=None):
    shared = {"epilog": SETUP, "formatter_class": argparse.RawDescriptionHelpFormatter}
    parser = argparse.ArgumentParser(
        prog="rustai", description="Search and read the web for a local model.", **shared)
    parser.add_argument("--version", action="version", version=f"%(prog)s {__version__}")
    commands = parser.add_subparsers(dest="command")
    mcp = commands.add_parser(
        "mcp", help="run as an MCP server, on stdin and stdout",
        description="Run as an MCP server, on stdin and stdout. An app starts this for you.",
        **shared)
    mcp.add_argument("--max-tokens", type=int, default=2048, metavar="N",
                     help="size limit of a reply that names none, 256 to 8192 (default: 2048)")
    mcp.add_argument("--contact-email", metavar="ADDRESS",
                     help="sent to OpenAlex and Crossref, which answer named callers faster")
    args = parser.parse_args(argv)

    if args.command is None:
        parser.print_help()
        return 0

    from ._rustai import _serve_mcp

    # The server holds the main thread, so Python would never get to its own
    # handler and Ctrl-C would do nothing.
    signal.signal(signal.SIGINT, signal.SIG_DFL)
    _serve_mcp(args.contact_email, max(args.max_tokens, 0))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
