check_count=$1
shift
check_places= check_expected= check_separator= check_at=1
while [ "$check_at" -lt $((2 * check_count)) ]; do
    check_places="$check_places \"\${$check_at}\""
    check_expected="$check_expected$check_separator\${$((check_at + 1))}"
    check_separator='
'
    check_at=$((check_at + 2))
done
eval "check_expected=\"$check_expected\""
if check_found="$(eval "exec /usr/bin/stat -c %d:%i --$check_places" 2>/dev/null)" &&
    [ "$check_found" = "$check_expected" ]; then
    shift $((2 * check_count))
    exec "$@"
fi
printf '%s\n' 'SeedDesk: a file or folder this program was given was changed before it could start, so it was not started.' >&2
exit 77
