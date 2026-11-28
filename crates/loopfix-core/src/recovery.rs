//! Recovery guidance. Suggestions are diagnostic steps for the agent to take
//! within its existing authorization; LOOPFIX never executes anything itself.

pub fn suggestions(error_class: Option<&str>) -> Vec<String> {
    let v: &[&str] = match error_class.unwrap_or("unknown") {
        "tool_denied" => &[
            "The user's permission settings refused this call. Do not retry it or look for a workaround.",
            "Explain what you were trying to do and let the user decide.",
        ],
        "permission_denied" => &[
            "Do not retry the same action: the permission decision will not change on its own.",
            "Ask the user whether this action is wanted, or choose an approach that does not need the denied permission.",
        ],
        "command_not_found" => &[
            "Verify the tool is installed and on PATH (e.g. `command -v <tool>`), or use an available alternative.",
            "Check whether the project expects a local binary (node_modules/.bin, a virtualenv, ./gradlew).",
        ],
        "module_not_found" => &[
            "Check that dependencies are installed in the environment that actually runs the command (which python/node, active venv).",
            "Compare the import name with the installed package name and the project's dependency manifest.",
        ],
        "dependency_conflict" => &[
            "Read the resolver output to find the two conflicting constraints before changing versions.",
            "Avoid blanket force/legacy flags; ask the user before rewriting lockfiles.",
        ],
        "network" => &[
            "Check connectivity/proxy/DNS once instead of retrying; network errors rarely fix themselves within seconds.",
            "If the resource is optional, continue offline or ask the user.",
        ],
        "timeout" => &[
            "Narrow the scope (single test/file) or run the command in the background and poll its output.",
            "Check for a hang (waiting on input, server not started, deadlock) before increasing the timeout.",
        ],
        "out_of_memory" => &[
            "Reduce parallelism or input size; repeated identical runs will hit the same limit.",
        ],
        "syntax_error" | "compile_error" | "type_error" => &[
            "Read the first reported error (file:line) in full; later errors are often cascades.",
            "Re-read the exact region of the file before editing it again; the code may differ from what you remember.",
        ],
        "test_failure" => &[
            "Read the assertion's expected vs actual values and confirm which side is wrong before editing.",
            "Run only the failing test with full output to see the real cause.",
        ],
        "file_not_found" => &[
            "List the directory and confirm the path relative to the current working directory.",
            "Check whether an earlier step that should have created the file actually succeeded.",
        ],
        "edit_mismatch" => &[
            "Re-read the file before editing: its current contents differ from the text you are trying to replace.",
        ],
        _ => &[
            "Re-read the full error output and state the root cause before retrying.",
            "Change one variable (code, environment, command, or input) before the next attempt.",
        ],
    };
    v.iter().map(|s| s.to_string()).collect()
}

pub fn general_reset() -> Vec<String> {
    vec![
        "Summarize what has been tried and what each attempt showed.".into(),
        "Re-check one assumption (environment, file contents, the command actually run).".into(),
        "Pick a different strategy, or ask the user if you are blocked on something only they can resolve.".into(),
    ]
}
