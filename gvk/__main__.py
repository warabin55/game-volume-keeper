"""CLI エントリポイント: python -m gvk [tray] [--background]"""

from __future__ import annotations

import sys

from gvk.tray import run_tray
from gvk.updater import is_update_restart


def main(argv: list[str] | None = None) -> int:
    args = sys.argv[1:] if argv is None else argv
    if not args:
        return run_tray(background=is_update_restart())
    # Existing trayhost tasks and Run registrations may still pass bare "tray".
    if args in (["tray"], ["--background"], ["tray", "--background"]):
        return run_tray(background=True)
    if sys.stderr is not None:
        print("Usage: python -m gvk [tray] [--background]", file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
