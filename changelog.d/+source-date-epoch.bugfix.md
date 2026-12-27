`scripts/source-date-epoch.sh` reads the commit date when the global git
config cannot be written. It marks the checkout as `safe.directory` on
each git lookup instead of saving that setting in the global config.
