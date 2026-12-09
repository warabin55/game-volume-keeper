"""CLI エントリポイント: python -m gvk [tray]"""

from __future__ import annotations

import sys

from gvk.tray import run_tray


def main(argv: list[str] | None = None) -> int:
    args = sys.argv[1:] if argv is None else argv
    if not args or args[0] == "tray":
        return run_tray()
    print(f"Usage: python -m gvk [tray] (unknown arg: {args[0]})", file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
