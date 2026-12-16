# T-016: Side panel tabs: Details, Context, Background tasks, Processes, agents
> The right panel is a strip of closable tabs; Context and Processes show what the session's CLI reports.
- **priority**: high
- **effort**: L
- **completed**: 2026-12-17

## Criteria
- [x] Scenario: the panel holds several tabs
  - Given a session open in the app
  - When the user picks Context and Background tasks from the panel's + menu
  - Then each opens as a closable tab beside Details, and closing the last tab closes the panel
  - Proof: Dev B on the new host, screenshots /tmp/real-context2.png and /tmp/real-tasks.png, 2026-12-17
- [x] Scenario: a finished background agent stays listed
  - Given a session whose background agents (launched without run_in_background) have finished
  - When the user opens Background tasks
  - Then they show under Finished, and clicking one opens its agent tab
  - Proof: Dev B, "Finished 5" lists "Client: right panel tabs" and "Host: context detail + processes", /tmp/real-tasks.png, 2026-12-17
- [x] Scenario: Context shows what fills the window
  - Given a session whose CLI runs
  - When the user opens Context
  - Then it shows the model, used of window, and the every-request and conversation categories with their items, from get_context_usage
  - Proof: Dev B, claude-opus-5-5 233k of 400k with categories, /tmp/real-context2.png; mapping test context_detail_reads_the_cli_full_reply, 2026-12-17
- [x] Scenario: Processes shows the CLI's process tree
  - Given a session whose CLI runs
  - When the user picks Processes from the panel's + menu
  - Then its tab lists the CLI and its children with PID, CPU, memory and running time, and Interrupt shows only during a turn, Restart CLI only while a CLI runs
  - Proof: Dev B, claude pid 88478 with 5 children (bash, git, zsh, sleep), /tmp/real-processes.png; Details without it, /tmp/real-details3.png; integration test restart_cli_ends_the_process_and_the_next_prompt_resumes, 2026-12-17

## Next
Finished tasks show no duration: the transcript has no end time for a background task. The version text truncates in a narrow panel.
