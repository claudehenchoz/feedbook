#!/bin/sh
# Started by NickelMenu. Arguments go to feedbook, e.g. --url for a single feed.

cd "$(dirname "$0")" || exit 1

if ! command -v qndb >/dev/null; then
    # Without NickelDBus there is no way to show anything; update anyway.
    exec ./feedbook "$@"
fi

# At low priority the dialog comes up sooner and the Kobo stays responsive.
NICE=
command -v nice >/dev/null && NICE="nice -n 10"

$NICE ./feedbook --kobo-ui "$@"
EXIT=$?

# Feedbook shows its own errors. Codes from 126 on mean that it could not be
# started or was killed, perhaps leaving its dialog behind.
if [ $EXIT -ge 126 ]; then
    qndb -m dlgConfirmClose
    qndb -m mwcToast 5000 "Feedbook stopped unexpectedly ($EXIT)"
fi
