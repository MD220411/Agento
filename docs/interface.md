[Agento](../README.md) · [Documentation](../README.md#documentation)

# The interface

In the project directory, `agento` opens the interface and starts llama.cpp if it is not running yet. Your home folder and the root of a drive are no projects, unless they hold a Git repository or an `agento.toml`. Agento does not work there: it offers the projects it last worked in, and the number of one opens it. If there are none yet, it stops. Then make a folder for your project first.

<img src="../assets/start.png" alt="Agento's start screen: at every stage the diagram explains what will happen there" width="900">

## Give an order

Describe what you want built and send it with Enter. This works even while the model is still loading. Agento does everything else on its own.

The more precise your order, the better the result. Say

- what the program should be able to do, with the commands, the rules and the error cases,
- what it is built with,
- what already exists.

Ctrl+J starts a new line, and pasted text may be long. You can also [speak](voice.md#speak-instead-of-typing). Every sentence counts later: the [final check](how-it-works.md#6-final-check) goes through your order sentence by sentence.

## Step in

- **Answer:** If the planner asks something, your next input is the answer, and a [talk](talk.md) begins. Enter without text begins the work.
- **Add:** What you write during the work belongs to the order. It applies to all tasks that begin after that and to the final check.
- **Pause:** Esc pauses all agents. In the talk before the plan it stops the answer. While an order waits for the model, Esc keeps it from beginning by itself.
- **Continue:** Enter without text continues from there, also after an error or a restart. In the talk before the plan it begins the work.
- **Undo:** `/undo` discards an open order or takes the last finished one out of the project again. Pause running work with Esc first.
- **Apply anyway:** `/apply` brings a paused order into the project as it is right now: without the open tasks and without the final check. The [result](result.md) then says what is not proven.

## The views

The **Flow** view shows the path of your order as a diagram. Every stage says what is happening there right now: what the planner is reading, which agent is working on what and for how long, which task is with the reviewer, how many are already merged and what the final check has measured.

| Color | Meaning |
|---|---|
| Yellow | work is going on |
| Green check mark | done |
| Orange | defects, and what needs you |
| Gray | still waiting |

Below the diagram are the latest messages.

**The line above the input** says in every view what Agento is doing, how far the order is and how long it has taken. After a crash, the time of the stage that ran then may be missing. While testers write the test cases, it counts the parts of the order that have theirs (`9 of 30 test parts`). From the third part on, the final check names the time that is left for the writing as a span (`45-95 min of writing left`). Cross-check and corrections come after that. If the line says that Agento waits for you, it names at the right what is missing of the model, such as `no model server`: nothing you begin gets any further before that is there.

**The row below the input** shows in every view the keys for what you can do right now, and what Enter does at that moment.

<img src="../assets/check.png" alt="The flow during the final check: all six tasks are merged, 4 of 10 parts of the order have their test cases, 5 to 11 minutes of writing are left" width="900">

<sub>Sample data</sub>

↑ and ↓ select a stage or an agent, Enter opens it and shows its work step by step, Esc goes back. Tab switches to the other views:

- **Overall plan:** the document everyone works from, with your additions and the checks of the whole. During the talk before the plan it is called **Brief** and shows [that](talk.md#the-brief).
- **Tasks:** every task with its state, task plan, defects found and result.
- **Changes:** what the order has changed in the merged project so far, or without an open order the changes in your project, as a diff.
- **Log:** orders, questions, answers, additions, messages and reports in order. The single steps of an agent are with its task. What stands at the end of the log is not repeated above the input.
- **Help:** keys, commands and colors.

In a window narrower than 76 columns or with little height, the flow appears as a list. So it does during a talk in a window with fewer than 33 rows. If the list does not fit either, ↑ and ↓ bring the rest into sight.

When an order is over or stuck, and during a talk before the plan, the text comes first. If neither the diagram nor the list has room beside all of it, the flow becomes a strip that shows the whole path in one row or a few:

```
✓ Input › ✓ Planner › ✓ Split › ✓ Agents › ✓ Review and test › ✓ Merge ›
! Final check › ✓ Result
```

↑, ↓ and Enter work there as well. The row below the strip says what the selected stage or agent has to say. As long as the text does not fit, the strip has two rows at most, and in a tiny window only the one that matters: with the selected stage, or with the one that needs you. A `›` at its left edge then says that something comes before. If there is no room for the question and the strip, the strip goes. What has no room at all is in the log.

If Agento asks during the work whether it may use a [server on the internet](model-servers.md#a-server-on-the-internet), the question covers the latest message, and the diagram stays as it is. Only where it has no room beside the question, as in a window of 80 × 24, the flow is a list until you have answered.

## Keys

| Key | Effect |
|---|---|
| Enter | send; without text open what is selected, allow a [server on the internet](model-servers.md#a-server-on-the-internet) that waits for that, else continue, or begin the work in the talk before the plan |
| Ctrl+J | new line, on Linux also Alt+Enter, on Windows Shift+Enter |
| Ctrl+T | [speak instead of typing](voice.md#speak-instead-of-typing), and end that |
| Esc | back to the flow, there refuse such a server, pause the work, stop an answer or keep an order from beginning |
| Tab, Shift+Tab | switch views |
| ↑ ↓ | select a stage or task, else scroll |
| PgUp PgDn, Ctrl+Home, Ctrl+End | scroll by page, to the start, to the end |
| Ctrl+O | all details: every step, diffs, outputs, thoughts of the model |
| Ctrl+P, Ctrl+N | earlier and later inputs, last what you have not sent yet |
| Ctrl+C | pause, else clear the input, else quit |

## Commands

There are no commands for the path itself; it always applies. After `/`, the commands that would do something right now are offered. The help lists them all.

| Command | Effect |
|---|---|
| `/model` | switch the model of the main server; also starts models that are on this computer. `/model keep` writes it to your own configuration, otherwise it applies until Agento exits |
| `/undo` | discard the open order or undo the last one |
| `/apply` | apply unfinished work to the project anyway |
| `/network on`, `/network off` | network for commands in the container; remembered for the project |
| `/container on`, `/container off` | run commands in the container or with your permissions |
| `/export` | save the overall plan, tasks and logs to `.agento/history.txt`, also what was done before the last start |
| `/aloud on`, `/aloud off` | [read aloud](voice.md#let-agento-read-aloud) what Agento asks and how an order ends, or only write; remembered in your own configuration |
| `/server` | switch the main server; without an address it asks once more about one that you have refused |
| `/search` | see whether the server is still there, and search again for `llama-server` and models on this computer |
| `/tools`, `/steps` | mode of the tool calls (for all servers; asks the others again), step limit per attempt |
| `/save` | save servers and models to `agento.toml`, without keys: they stay in your own configuration. A password in an address is saved with it |
| `/quit` | quit |
