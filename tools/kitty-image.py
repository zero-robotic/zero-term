#!/usr/bin/env python3
"""Display a PNG with Kitty direct transmission, optionally snapping to whole rows.

Works over SSH; does not ask the terminal to open local files.
Example: python3 tools/kitty-image.py picture.png --rows 12
"""
import argparse
import base64
import struct
import sys


def packet(fields, payload=b""):
    return b"\x1b_G" + fields.encode("ascii") + b";" + payload + b"\x1b\\"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("png")
    parser.add_argument("--rows", type=int, help="exact display height in terminal rows")
    parser.add_argument("--snap-rows", action="store_true", help="round the natural height to whole rows when terminal pixel dimensions are available")
    parser.add_argument("--id", type=int, default=42)
    args = parser.parse_args()
    with open(args.png, "rb") as source:
        data = source.read(64 * 1024 * 1024 + 1)
    if len(data) > 64 * 1024 * 1024 or len(data) < 24 or not data.startswith(b"\x89PNG\r\n\x1a\n"):
        parser.error("expected a PNG smaller than 64 MiB")
    width, height = struct.unpack(">II", data[16:24])
    if not width or not height or not 1 <= args.id <= 0xffffffff:
        parser.error("image dimensions and --id must be positive (ID <= 4294967295)")
    rows = args.rows
    if args.snap_rows and rows is None:
        try:
            import fcntl
            import termios
            lines, cols, px_width, px_height = struct.unpack("HHHH", fcntl.ioctl(sys.stdout.fileno(), termios.TIOCGWINSZ, b"\0" * 8))
            if not lines or not px_height:
                raise ValueError("terminal does not report pixel size; use --rows")
            cell_height = px_height / lines
            desired = max(1, int(height / cell_height + 0.5))
            max_rows = max(1, int(px_width * height / width / cell_height)) if px_width else desired
            rows = min(desired, max_rows)
        except (ImportError, OSError, ValueError) as error:
            parser.error(str(error))
    if rows is not None and rows < 1:
        parser.error("--rows must be positive")
    encoded = base64.b64encode(data)
    for start in range(0, len(encoded), 4096):
        fields = f"m={int(start + 4096 < len(encoded))}"
        if start == 0:
            fields = f"a=T,t=d,f=100,i={args.id},q=2," + (f"r={rows}," if rows else "") + fields
        sys.stdout.buffer.write(packet(fields, encoded[start:start + 4096]))
    sys.stdout.buffer.write(b"\r\n")
    sys.stdout.buffer.flush()


if __name__ == "__main__":
    main()
