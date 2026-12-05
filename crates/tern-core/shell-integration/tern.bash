# Tern shell integration for bash. It tells the terminal when each command
# line starts to run (OSC 133;C) and when it has finished, with its exit
# status (OSC 133;D), and marks where each prompt begins (OSC 133;A).
#
# Load it from the end of ~/.bashrc, after anything that sets PROMPT_COMMAND:
#
#   [[ -n $TERN_SHELL_INTEGRATION_DIR ]] && source "$TERN_SHELL_INTEGRATION_DIR/tern.bash"
#
# bash 4.4 and later show PS0 as a command line starts to run, which is how
# the start is noticed. Older versions, such as macOS's /bin/bash, notice it
# with a DEBUG trap, unless another DEBUG trap is already set.

[[ $- == *i* ]] || return 0
[[ -n ${_tern_bash_loaded-} ]] && return 0
_tern_bash_loaded=1
# 1 while a command line the user entered runs, until the next prompt.
_tern_bash_running=0
# 1 from a prompt until the command line after it starts (DEBUG trap only).
_tern_bash_armed=0
# Always empty: PS0 takes a part of it, to have arithmetic done unseen.
_tern_bash_none=

_tern_bash_precmd() {
    # First, before anything else changes it: how the command line ended.
    local ret=$?
    _tern_bash_armed=0
    if [[ $_tern_bash_running == 1 ]]; then
        _tern_bash_running=0
        builtin printf '\033]133;D;%s\007' "$ret"
    fi
    builtin printf '\033]133;A\007'
    _tern_bash_keep_arming_last
    # Whatever runs after this in PROMPT_COMMAND sees the same status.
    return "$ret"
}

# First in PROMPT_COMMAND, so the status is read before anything changes it.
if [[ "$(builtin declare -p PROMPT_COMMAND 2>/dev/null)" == "declare -a"* ]]; then
    PROMPT_COMMAND=(_tern_bash_precmd "${PROMPT_COMMAND[@]}")
else
    PROMPT_COMMAND="_tern_bash_precmd${PROMPT_COMMAND:+$'\n'$PROMPT_COMMAND}"
fi

if (( BASH_VERSINFO[0] > 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] >= 4) )); then
    _tern_bash_keep_arming_last() { :; }
    # The arithmetic sets the flag in this shell (command substitution would
    # not), as the offset of a substring of nothing, so nothing shows.
    PS0+='${_tern_bash_none:$((_tern_bash_running=1)):0}\e]133;C\a'
else
    # The DEBUG trap runs before every simple command, the prompt's own
    # included. It is armed last thing before the prompt, so the first
    # command after that is the command line's.
    _tern_bash_arm() {
        _tern_bash_armed=1
    }
    # Something added to PROMPT_COMMAND later would come after the arming.
    _tern_bash_keep_arming_last() {
        if [[ $PROMPT_COMMAND != *$'\n'_tern_bash_arm ]]; then
            PROMPT_COMMAND="${PROMPT_COMMAND//$'\n'_tern_bash_arm/}"$'\n'_tern_bash_arm
        fi
    }
    _tern_bash_debug() {
        [[ $_tern_bash_armed == 1 ]] || return 0
        # Completion functions are not the command line, nor are the
        # prompt's own commands when a line ran nothing.
        [[ -n ${COMP_LINE-} ]] && return 0
        case $BASH_COMMAND in
            _tern_bash_precmd | _tern_bash_arm) return 0 ;;
        esac
        _tern_bash_armed=0
        _tern_bash_running=1
        builtin printf '\033]133;C\007'
    }
    _tern_bash_keep_arming_last
    if [[ -z "$(builtin trap -p DEBUG)" ]]; then
        builtin trap '_tern_bash_debug' DEBUG
    fi
fi
