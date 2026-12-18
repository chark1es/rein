#!/bin/sh
# Acknowledge the turn, then exit without turn/completed once the next prompt is queued.
while IFS= read -r line; do
    id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
    [ -n "$id" ] || continue
    case "$line" in
        *'"method":"turn/start"'*)
            printf '{"id":%s,"result":{"turn":{"id":"turn"}}}\n' "$id"
            while [ ! -f queued ]; do sleep 0.05; done
            if [ -f limit-first ]; then
                echo '{"method":"error","params":{"willRetry":false,"error":{"message":"try later","codexErrorInfo":"usageLimitExceeded"}}}'
            fi
            echo '429 Too Many Requests resets in 2h' >&2
            exit 1 ;;
        *'"method":"thread/start"'*)
            printf '{"id":%s,"result":{"thread":{"id":"root"}}}\n' "$id" ;;
        *) printf '{"id":%s,"result":{}}\n' "$id" ;;
    esac
done
