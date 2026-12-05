# Tern shell integration for zsh. It tells the terminal when each command
# line starts to run (OSC 133;C) and when it has finished, with its exit
# status (OSC 133;D), and marks where each prompt begins (OSC 133;A).
#
# Tern loads this into zsh by itself unless the shell-integration setting is
# false. To load it yourself, put this line at the end of ~/.zshrc:
#
#   [[ -n $TERN_SHELL_INTEGRATION_DIR ]] && source "$TERN_SHELL_INTEGRATION_DIR/tern.zsh"

[[ -o interactive ]] || return 0
(( ${+_tern_zsh_loaded} )) && return 0
typeset -g _tern_zsh_loaded=1
# 1 while a command line the user entered runs, until the next prompt.
typeset -gi _tern_zsh_running=0

_tern_zsh_precmd() {
  # First, before anything else changes it: how the command line ended.
  local ret=$?
  emulate -L zsh
  if (( _tern_zsh_running )); then
    _tern_zsh_running=0
    builtin print -rn -- $'\e]133;D;'$ret$'\a'
  fi
  builtin print -rn -- $'\e]133;A\a'
}

_tern_zsh_preexec() {
  emulate -L zsh
  _tern_zsh_running=1
  builtin print -rn -- $'\e]133;C\a'
}

builtin autoload -Uz add-zsh-hook
add-zsh-hook precmd _tern_zsh_precmd
add-zsh-hook preexec _tern_zsh_preexec
