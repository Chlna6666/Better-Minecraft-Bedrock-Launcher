"""Read-only native PE validation for Windows build inputs."""
import argparse
from pathlib import Path

from package_windows import ARCHITECTURES, verify_architecture


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arch", choices=ARCHITECTURES, required=True)
    parser.add_argument("--dll", type=Path, action="append", default=[])
    parser.add_argument("--exe", type=Path, action="append", default=[])
    args = parser.parse_args()
    if not args.dll and not args.exe:
        parser.error("at least one --dll or --exe is required")
    for paths, expected_dll in ((args.dll, True), (args.exe, False)):
        for path in paths:
            verify_architecture(path, args.arch, expected_dll=expected_dll)
            print(f"Verified {args.arch} {'DLL' if expected_dll else 'EXE'}: {path}")


if __name__ == "__main__":
    main()
