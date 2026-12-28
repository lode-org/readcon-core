`meson install --tags runtime` installs `libreadcon_core.dylib` on macOS.
Meson leaves `.dylib` untagged, so macOS `--tags=runtime` wheels omitted it.
