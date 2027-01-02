[Agento](../README.md) · [Documentation](../README.md#documentation)

# Scripts and the command line

```sh
agento task "Build a CLI in Python that writes invoices from a CSV file as PDFs"
agento task "$(cat order.md)"
```

`agento task` takes [the same path](how-it-works.md) as the interface. Progress goes to standard error, each line with the number of its task. What Agento has counted and the report at the end go to standard output. In a terminal the progress has the terminal's own colors, and none if `NO_COLOR` is set.

- The [talk before the plan](talk.md) works in the terminal too: a line is an answer, and so is a text pasted in one piece. An empty line begins the work if you enter it after the question stands there, and so does the end of the input. After a talk, Agento prints the brief first. With `--yes` or without a terminal the planner asks nothing and decides itself.
- If the model server fails at every request of the talk, `agento run --yes` begins the work with your last words in the brief.
- If an order is still open, the text adds to it. `agento run` continues it without text, for example after Ctrl+C.
- Agento stops in the same way as with Ctrl+C once nobody reads either of its outputs any more, as with `agento task "…" 2>&1 | head`.
- A file that takes the progress, as with `agento task "…" 2> agento.log` or `| tee agento.log`, has to be outside the project or ignored by Git. Otherwise every new line in it is a change of your project, after which Agento checks the result once more, and in the end the result is not delivered.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | the result is in the project and nothing is left unproven |
| 2 | the result is in the project, but the line [`Not proven:`](result.md#not-proven) names something |
| 1 | the result is not in the project: the order is stuck or was canceled, Agento could not start, or the arguments are wrong |

## All commands

| Command | Effect |
|---|---|
| `agento` | open the [interface](interface.md) |
| `agento task "…"` | run an order without it |
| `agento run` | continue the open order |
| `agento status` | [show the order](#agento-status), with `--all` a line for every project |
| `agento serve` | [show all projects in the browser](browser.md), with `--port <N>` on a certain port, with `--no-open` without starting a browser |
| `agento setup` | get [Podman](containers.md#set-up-podman), and [llama.cpp and a model](llama-cpp.md#set-it-up-with-agento-setup) that fits this computer, and remember how to start them |
| `agento setup --remove` | [delete what Agento has downloaded](install.md#remove), after a question |
| `agento doctor` | [check this computer](#agento-doctor) |
| `agento probe` | [measure the model server](probe.md) |
| `agento clean` | [delete what no open work needs](#agento-clean) |
| `agento update` | [install the latest version](install.md#update) |

| Option | Effect |
|---|---|
| `--dir <folder>` | another project directory than the current one |
| `--config <file>` | another file than `agento.toml` in the project |
| `--url`, `--model`, `--context`, `--tools` | another [model server](model-servers.md) for this run, another model, its context, the mode of the tool calls |
| `--steps <N>` | overrides `limits.steps`, for example `agento --steps 5` |
| `--yes` | `task` and `run` plan without questions, `setup` does its work without asking, but installs no Podman and downloads no model |
| `--network`, `--no-container` | [network for commands](containers.md), or no container |

## `agento status`

Shows the order of the project with [what Agento has counted](result.md) about it, how long each stage took, its tasks and what became of them. Below that are the combined [metrics](configuration.md#metrics) of everything Agento has applied and undone.

For an open order the counts stand under `So far:` as soon as its test cases have run. While testers write, it says how many parts of the order have their test cases, how long a tester takes for one and, from the third part on, how long the writing will still take. Under `Times:` it lists how long every stage and every step of the final check took, with the tokens written there and the tokens per second.

`agento status --all` shows a line for every project on this computer that Agento knows, wherever you call it:

```
shop    works · Agents · open in a terminal
ledger  waits for you · Planner
notes   cut off · Final check
blog    done
```

- **works:** an Agento works on the order right now, or `agento task` and `agento run` wait for its model to start.
- **waits for you:** the talk before the plan has a question or a brief for you, or has not answered your last words because you stopped it. Or a window needs you before anybody gets any further: to allow a model server outside, to choose a model, to correct your configuration, or to bring back a file that the [start command](llama-cpp.md#the-start-command) needs.
- **waits for the model server:** every server that could go on with the order is away, still loads its model, or has to come from an [`agento setup`](llama-cpp.md#set-it-up-with-agento-setup) that is at work. Agento tries again by itself.
- **stuck:** the order cannot go on by itself; `agento status` in that project says why.
- **done**, **done, not proven**, **done, not guaranteed:** the order is over. `agento status` in that project says what is [not proven](result.md) or [not guaranteed](result.md#not-guaranteed).
- **paused**, **cut off:** nobody works on the open order. If it is cut off, its Agento ended in the middle of the work. `agento` or `agento run` continues both, unless the project is open in a terminal: then the order goes on there.
- **open in a terminal:** a window or `agento task` has the project, also while it only waits, for you or for the model server.
- **open in an older Agento:** an older version has the project, for example in a window from before an update. It does not show whether it works.
- **folder does not answer:** the project is on another computer or a drive that says nothing within a second. What Agento knows of its order is there all the same.

Looking changes nothing and does not disturb an Agento that works or starts. Projects whose folder is gone are named by `agento doctor`. [`agento serve`](browser.md) shows the same in the browser, with more about each project, and stays up to date.

## `agento doctor`

Checks what Agento finds on the computer: Git, shell, protection of the commands and whether [Podman or Docker works](containers.md#if-it-does-not-work), every model server with context and slots and what to do if the context is too small, the files that the start command needs, the measurement by [`agento probe`](probe.md) including the quality per role, and the checks. It starts nothing while doing so, only Ollama and LM Studio load their model to say its context, and exits with an error if no task can run this way. Run it in the folder of a project: like the interface, it refuses your home folder.

## `agento clean`

Deletes the folders of agents that nobody uses and that hold no open work, along with their conversations, and the [logs](working-copy.md#the-log-of-an-order) of all orders that are over. Finished orders can no longer be undone after that. It refuses while Agento is open in the project. If it cannot read whether a folder holds open work, it leaves the folder and names the file. It also names logs that it could not delete, and leaves all logs of the project if it cannot read whether an order is still open.

If Agento ends hard while it replaces one of its files, a file such as `agento.toml.4711-3.new` stays beside it. Beside your own configuration it may hold a key, so Agento deletes it the next time you open the interface or run an order, and so does `agento clean`. Only one that is younger than half a minute stays, because another window may still be writing it.

An Agento or an `agento setup` that has ended hard also leaves files such as `setup-8080.lock`. They stop nobody, and `agento clean` deletes those that no Agento holds right now.

Projects whose folder no longer exists are only named by `agento clean` and `agento doctor`, because only you know whether a drive is merely missing right now. `agento clean --gone` cleans up their folders instead of those of the current project. What stays because it holds open work is listed with its path, for deleting by hand.

Folders from before 0.8.5 name their project only once it is opened again; `--gone` only counts the rest. The metrics of a project (`budgets.json`) survive `agento clean` and go with `--gone` when the project no longer exists.
