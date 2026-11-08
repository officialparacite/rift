# To see diff
git diff --name-only | fzf \
  --ansi \
  --preview="git diff --color=always -- {} | delta --side-by-side -w \${FZF_PREVIEW_COLUMNS:-\$COLUMNS}" \
  --preview-window="right:70%"

# To see log
git log --oneline --color=always | fzf \
  --ansi \
  --no-sort \
  --preview="git show --color=always {1} | delta" \
  --preview-window="right:60%"

# To see stash
git stash list | fzf --ansi --no-sort --layout=reverse --preview="echo {} | cut -d':' -f1 | xargs git stash show -p --color=always | delta" --preview-window="right:60%"
