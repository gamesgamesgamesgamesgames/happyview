#!/bin/sh
set -e

# The image's other binary runs as itself; everything else is happyview's.
if [ "$1" = "happyview-codemod" ]; then
    shift
    exec happyview-codemod "$@"
fi

exec happyview "$@"
