"""Load the prebuilt Rust extension matching this Python runtime and platform."""

from __future__ import annotations

import importlib
import importlib.util
import os
import platform
import sys
from pathlib import Path
from types import ModuleType

_DLL_DIRECTORY_HANDLES: list[object] = []


def _platform_directory() -> str | None:
    system = platform.system().lower()
    machine = platform.machine().lower()
    aliases = {"amd64": "x86_64", "x64": "x86_64", "aarch64": "arm64"}
    machine = aliases.get(machine, machine)

    if system == "windows" and machine == "x86_64":
        return "windows_amd64"
    if system == "linux" and machine == "x86_64":
        return "linux_x86_64"
    if system == "darwin" and machine in {"x86_64", "arm64"}:
        return f"macos_{machine}"
    return None


def load_page_index_extension() -> ModuleType:
    """Load the bundled CPython 3.14 extension, with a local-build fallback."""
    if sys.version_info[:2] != (3, 14):
        raise ImportError(
            "The bundled PDF index extension currently supports Python 3.14. "
            "Install the app with a Python 3.14 tool environment."
        )

    platform_dir = _platform_directory()
    if platform_dir is not None:
        native_dir = Path(__file__).parent / "_native" / platform_dir
        candidates = sorted(native_dir.glob("_page_index*.pyd"))
        candidates += sorted(native_dir.glob("_page_index*.so"))
        if candidates:
            if os.name == "nt":
                _DLL_DIRECTORY_HANDLES.append(os.add_dll_directory(str(native_dir)))
            module_name = "package._page_index"
            spec = importlib.util.spec_from_file_location(module_name, candidates[0])
            if spec is None or spec.loader is None:
                raise ImportError(f"Could not load the bundled PDF index extension at {candidates[0]}.")
            module = importlib.util.module_from_spec(spec)
            sys.modules[module_name] = module
            try:
                spec.loader.exec_module(module)
            except Exception:
                sys.modules.pop(module_name, None)
                raise
            return module

    # Keep locally built Maturin extensions usable for contributors.
    try:
        return importlib.import_module("package._page_index")
    except ImportError as exc:
        target = platform_dir or f"{platform.system()}-{platform.machine()}"
        raise ImportError(
            f"No bundled PDF index extension is available for {target}. "
            "Install the latest app package or build the Rust extension locally."
        ) from exc
