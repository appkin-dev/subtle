"""The installed app's core (PyInstaller's entry): `subtle-core --core` is what the
shell runs, `subtle-core mcp` is the MCP server Claude starts; anything else is
`python -m subtle`'s command line."""

import os
import sys

# PyInstaller and the AppImage point programs at their own libraries and data. This process
# has its libraries already; the programs it starts (llama-server, xdg-open, Claude Code)
# need the system's.
if sys.platform == "linux":
    os.environ["LD_LIBRARY_PATH"] = os.environ.pop("LD_LIBRARY_PATH_ORIG", "")
    if appdir := os.environ.get("APPDIR"):  # an AppImage's
        for name in ("GTK_THEME", "PYTHONDONTWRITEBYTECODE"):
            os.environ.pop(name, None)
    for name, value in list(os.environ.items()):
        if appdir and name not in ("APPDIR", "ARGV0"):
            os.environ[name] = value = ":".join(p for p in value.split(":") if not p.startswith(appdir))
        if not value:
            del os.environ[name]

if sys.argv[1:2] == ["mcp"]:
    del sys.argv[1]
    from subtle.mcp import main
else:
    from subtle.__main__ import main

sys.exit(main())
