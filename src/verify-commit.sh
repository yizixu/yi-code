# Embedded as a Git for Windows configured hook. Git supplies the phase as $1.
verify_review() {
    test "$1" = prepared || return 0
    while read -r old new ref; do
        case "$ref" in HEAD|refs/heads/*) ;; *) continue ;; esac
        if test "$ref" != "$YI_REVIEW_BRANCH" ||
           test "$(git symbolic-ref --quiet HEAD)" != "$YI_REVIEW_BRANCH" ||
           test "$old" != "$YI_REVIEW_HEAD" ||
           test "$(git rev-parse --verify "$new^{tree}")" != "$YI_REVIEW_TREE" ||
           ! git diff --cached --quiet --no-ext-diff "$YI_REVIEW_TREE" --; then
            echo '分支或暂存内容已变化，请重新核对后提交。' >&2
            return 1
        fi
        printf '%s\n' "$new" > "$YI_REVIEW_RECEIPT" || return 1
    done
}
verify_review
