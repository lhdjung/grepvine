ff () {
	local RG_PREFIX="rga --files-with-matches"
	local opener=open
	command -v open > /dev/null 2>&1 || opener=xdg-open
	# Enter opens the selected file and keeps fzf running; Esc quits.
	# Markdown opens via Obsidian, since vault notes aren't meant to be opened on their own.
	local open_cmd="f={}; case \$f in *.md) $opener \"obsidian://open?path=\$(printf %s \"\$(realpath \"\$f\")\" | jq -sRr @uri)\" ;; *) $opener \"\$f\" ;; esac < /dev/null > /dev/null 2>&1"
	FZF_DEFAULT_COMMAND="$RG_PREFIX '$1'" \
		fzf --sort --preview="[[ ! -z {} ]] && rga --pretty --context 5 {q} {}" \
			--phony -q "$1" \
			--bind "change:reload:$RG_PREFIX {q}" \
			--bind "enter:execute-silent:$open_cmd" \
			--preview-window="60%:wrap"
}
