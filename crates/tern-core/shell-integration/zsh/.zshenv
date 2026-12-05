# Tern starts zsh with ZDOTDIR set to the folder of this file, so that zsh
# reads this file first. It puts ZDOTDIR back the way it was (set, empty or
# not set at all), reads your own .zshenv from where zsh would have found
# it, and loads Tern's shell integration into interactive shells. zsh then
# reads the rest of your startup files (.zprofile, .zshrc, .zlogin) from
# your own ZDOTDIR or home, as it always does.

typeset -g _tern_zsh_script=${ZDOTDIR:h}/tern.zsh
if (( ${+TERN_ZSH_ZDOTDIR} )); then
  ZDOTDIR=$TERN_ZSH_ZDOTDIR
  builtin unset TERN_ZSH_ZDOTDIR
else
  builtin unset ZDOTDIR
fi

# zsh looks in ZDOTDIR whenever it is set, even to nothing, and in HOME
# otherwise.
typeset -g _tern_zsh_env=${ZDOTDIR-$HOME}/.zshenv
if [[ -r $_tern_zsh_env ]]; then
  builtin source -- $_tern_zsh_env
fi

if [[ -o interactive && -r $_tern_zsh_script ]]; then
  builtin source -- $_tern_zsh_script
fi
builtin unset _tern_zsh_script _tern_zsh_env
