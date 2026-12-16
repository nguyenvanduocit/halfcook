# T-016: Side panel: Details, Context, Background tasks, Processes, agents
> A VS Code-style icon bar on the window's right edge opens the side panel on one view; Context and Processes show what the session's CLI reports.
- **priority**: high
- **effort**: L
- **completed**: 2026-12-17

## Criteria
- [x] Scenario: the icon bar opens and closes the panel
  - Given a session open in the app
  - When the user clicks Context in the icon bar, then clicks it again
  - Then the panel shows Context under a "Context" heading, then closes; the bar stays
  - Proof: Dev B, /tmp/c3.png (open on Context) and /tmp/c2.png (closed, bar visible), 2026-12-17
- [x] Scenario: an opened agent gets its own icon
  - Given a running background agent
  - When the user opens it from its tool card or Background tasks
  - Then a Bot icon with a blue dot joins the bar below a separator, and the heading's X takes it off the bar
  - Proof: mock_agent_pane, crates/cove/target/real-side-reopened.png, 2026-12-17
- [x] Scenario: a finished background agent stays listed
  - Given a session whose background agents (launched without run_in_background) have finished
  - When the user opens Background tasks
  - Then they show under Finished, and clicking one opens its agent in the panel
  - Proof: Dev B, "Finished 5" lists "Client: right panel tabs" and "Host: context detail + processes", /tmp/real-tasks.png, 2026-12-17
- [x] Scenario: Context shows what fills the window
  - Given a session whose CLI runs
  - When the user opens Context
  - Then it shows the model, used of window, and the every-request and conversation categories with their items, from get_context_usage
  - Proof: Dev B, claude-opus-5-5 233k of 400k with categories, /tmp/real-context2.png; mapping test context_detail_reads_the_cli_full_reply, 2026-12-17
- [x] Scenario: Processes shows the CLI's process tree
  - Given a session whose CLI runs
  - When the user clicks Processes in the icon bar
  - Then the panel lists the CLI and its children with PID, CPU, memory and running time, and Interrupt shows only during a turn, Restart CLI only while a CLI runs
  - Proof: Dev B, claude pid 88478 with 5 children (bash, git, zsh, sleep), /tmp/real-processes.png; Details without it, /tmp/real-details3.png; integration test restart_cli_ends_the_process_and_the_next_prompt_resumes, 2026-12-17

## Next
Finished tasks show no duration: the transcript has no end time for a background task. The version text truncates in a narrow panel.
