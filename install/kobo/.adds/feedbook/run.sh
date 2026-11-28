#!/bin/sh

# 1. Show a toast that it started (1000 = 1 second)
qndb -m mwcToast 1000 "Feedbook is downloading articles..."

# 2. Run feedbook and capture its output and exit status. The status is read
# before the output goes through `tail`: after a pipeline, $? is the status of
# its last command, not feedbook's (and this shell may not have `pipefail`).
OUTPUT=$(/mnt/onboard/.adds/feedbook/feedbook)
EXIT=$?
REPORT=$(printf '%s\n' "$OUTPUT" | tail -1)

# 3. Check if successful
if [ $EXIT -eq 0 ]; then
    # Make sure the file is actually written to the disk before scanning
    sync 
    
    # Show your success message! 
    qndb -m mwcToast 4000 "$REPORT"
    
    # Safely trigger the native "Importing content..." screen.
    # The -t 30000 and -s wait for the import sequence to finish before closing the script.
    qndb -t 30000 -s pfmDoneProcessing -m pfmRescanBooksFull

else
    # Show an error message if the Rust app panicked or failed
    qndb -m mwcToast 4000 "Feedbook failed to update."
fi
