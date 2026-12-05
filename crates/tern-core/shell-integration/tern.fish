# Tern shell integration for fish. It tells the terminal when each command
# line starts to run (OSC 133;C) and when it has finished, with its exit
# status (OSC 133;D), and marks where each prompt begins (OSC 133;A).
#
# Load it from ~/.config/fish/config.fish:
#
#   if set -q TERN_SHELL_INTEGRATION_DIR
#       source "$TERN_SHELL_INTEGRATION_DIR/tern.fish"
#   end

if status is-interactive; and not set -q __tern_fish_loaded
    set -g __tern_fish_loaded 1

    function __tern_fish_command_start --on-event fish_preexec
        printf '\e]133;C\a'
    end

    function __tern_fish_command_end --on-event fish_postexec
        # $status here is the command line's.
        printf '\e]133;D;%s\a' $status
    end

    function __tern_fish_prompt --on-event fish_prompt
        printf '\e]133;A\a'
    end
end
