The Python coverage run builds readcon with the `zstd` feature, so the compressed extended XYZ tests can write `.zst` files.
The coverage environment `.venv-coverage-python` is ignored, and the release-rerun test copies an untracked directory instead of failing on it.
