# Loads the completions of piko in the language of the user. `command` passes over a function or an
# alias of the user named `piko`, which could ask for a password.
command piko __generate fish 2>/dev/null | source
