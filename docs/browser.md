[Agento](../README.md) · [Documentation](../README.md#documentation)

# All projects in the browser

```sh
agento serve
```

This opens a page in your browser that shows how it stands in all your projects at once and what each agent does, wherever you call it. It works beside every Agento that is open, starts no model and changes nothing: to answer, pause or continue, go to the terminal of the project.

<img src="../assets/browser.png" alt="The page in the browser: at the left all projects, first four that need the user, then two at work, then those that rest or are over. At the right the chosen one with the diagram, its tasks and the latest notes" width="900">

<sub>Sample data</sub>

## What it shows

**The list** has every project that Agento knows, in the same words as [`agento status --all`](command-line.md#agento-status). First comes what needs you, and of that what goes on least without you: a question that waits, then an order that is stuck, one that was cut off, and a model server that is away. Then comes what is at work, what rests, and what is over. The top of the page counts what needs you and what is at work, and so does the title of its tab.

What you have left alone for more than a week, stuck or cut off, is under `Not at work` and is not counted any more. Of `Not at work` and `Over` the page shows the first ten; a button shows the rest. If two projects have the same name, the end of their paths tells them apart.

**The project you choose** has

- what it needs from you, and what to do about it,
- how far it is: tasks merged, test parts written, test cases run,
- the diagram of the [interface](interface.md#the-views), with the same stages, names and signs,
- its tasks, what each agent does right now and for how long,
- the latest notes and the time at each stage,
- for an order that is stuck or over what Agento has counted, with everything that is [not proven](result.md#not-proven), the report and the names of the changed files.

The page moves on by itself, every second. While its tab is in the background it asks about every six seconds, or less often if your browser holds it back; the longest gap in our trials was two minutes. The count in the title of the tab is as old as that. When you come back to the tab, it asks at once. With hundreds of projects the list can be up to five seconds behind. If Agento no longer answers, it says so and since when, and keeps what it knew last. If the folder of the project you look at goes, because its drive is missing, the page says that too and shows no other project in its place. A folder on another computer that is away is called `folder does not answer`; Agento asks it again every minute. With the keyboard, Tab leads to the list, ↑ and ↓ go through it and Enter shows a project. Light or dark is what your system says.

## What an agent does

A click on a task or on a line of the diagram shows what was done there, and what is done right now. It is what the interface shows of an agent, and it comes from [the log of the order](working-copy.md#the-log-of-an-order), so it is still there afterwards.

<img src="../assets/browser-agent.png" alt="An agent at work: what it does now and for how long, a row with the signs of all others, folded what it was told, what the reviewer found and the changed files, and below them its steps: the review with the defect, and a command that failed with the end of its output" width="900">

<sub>Sample data</sub>

- **At the top** stands what the agent does at this moment and how long it has been at work. `reading the context` means that the model reads what it was told and all that was done so far, before it answers; that can take minutes. If nothing has come from the agent for a while, that stands there too.
- **What it was told** is folded below: the task plan, what is checked, the files. If its work was sent back, there is how often, and the first line of the last reason. `The model` says how full its context is and how fast it writes. Under the changed files, each one leads to the last step that changed it.
- **Its steps** come in their order: thoughts in one line, commands with their time and exit code, changes with the number of lines. A click unfolds one, with the lines that went and came or the output. Of what the agent thinks right now, the last lines are there without a click, and so is the end of the output of a step that failed. `cut off` stands at a command that ran when Agento ended.
- **Lines in between** say where the review, the way back to the agent and the merge begin.

`Planner` and `Split` lead to the planner, `Review and test` and `Merge` to that part of a task, `Final check` to the final check. Where nobody is right now, a line leads to the task that was there, or to the list of the tasks if there were several. The row of signs at the top goes from one to the next.

At the end of the steps, the page goes on with the agent. If you scroll up, it leaves you there, and `Now` at the top leads back to the end. It also waits while you mark text. Of a long log only the end is loaded; `Show earlier steps` gets up to 500 more each time. `The order`, Esc and the way back of your browser lead to the place where you were. In a wide window both are side by side. The keyboard reaches everything: Tab to the steps, ↑ and ↓ through them, Enter unfolds one.

If there is nothing to show, the page says why: the task has not begun, an older Agento has written no log, or the log was deleted, for example by [`agento clean`](command-line.md#agento-clean).

## Who can read it

What an agent has done has parts of your files in it, and what commands have printed. That can be from anywhere the agent or a command could read: a file such as `.env`, or one outside the project if [no container](containers.md) is in the way. Think of that before you share your screen or a picture of it.

The keys and passwords of your model servers and your speech server are not on the page: where a text has one of eight characters or more, or as much of one where the text was cut, there is `…`. Agento knows them from your configuration and that of the project:

- `api_key`, and the variable that `api_key_env` names,
- the password in an address, or the name there if it has no password,
- a header whose name says that it is secret, such as `Authorization`, `X-Api-Key` or `Cookie`,
- in the start command of a server, what stands behind a name that ends in `key`, `token`, `secret` or `password`, such as `--api-key` or `VLLM_API_KEY=`.

If it cannot read one of the two, the page shows no steps and nothing that models or you have written, says why, and tries again by itself. It does not know:

- a secret in a header with another name, or elsewhere in a start command,
- a key from an environment variable that is not set where `agento serve` runs,
- a key from another configuration that you have named with `--config`; it leaves out what stands there as `api_key = "…"`, and passwords in addresses,
- a key that you have changed since, unless this `agento serve` has seen the old one,
- any other password in your files.

The page is only for the browser that opens the address from your terminal. `agento serve` listens on `127.0.0.1`, which no other computer can reach, whatever the firewall says. Websites in the same browser and other users of the computer could reach that too, so there is more:

- **The address works once,** for two minutes, or for 15 if you carry it over yourself. The page gets a key for it, which is only in the memory of the page and of Agento, in no file. The address stays in the history of your browser and is worth nothing there.
- **Each start has a name of its own,** such as `agento-3f1c0a9be27d4465.localhost`. Whatever another program has left in your browser for `127.0.0.1` does not count for it.
- **Nobody else gets what your browser sends.** For such a name, a browser asks `::1` first, the other address that a computer has for itself. So Agento listens there too, and a program that waits for connections on all addresses gets none of them. If another program already has the port at one of the two, Agento does not use it.
- **Agento proves each answer.** If it has ended and something else takes its port, another program or an `agento serve` that you start later, the page shows nothing of what that one says, and asks no more.
- **A page that you load again has lost its key.** Press Enter in the terminal in which `agento serve` runs: that opens the page again or gives you a new address.
- **If an address is used twice while it counts,** somebody else may have seen it, or you have opened it from the history. Then no open page can be read any more, and the terminal says so. Enter opens a new one.
- **Without the key** there is only an empty page, without the name of a project.
- **The page loads nothing** from the internet, and nothing goes there.

It does not protect you from programs that run with your own permissions, nor from extensions of your browser that may read every page. Such programs can read [Agento's data](working-copy.md#where-the-data-is) anyway.

Agento answers 32 requests at a time. A program on this computer that keeps all of them busy can hold up the page, which then says that Agento is too busy. It reads nothing that way.

## End it

Ctrl+C in the terminal, or close the terminal. Then nothing listens any more, and every open page says that Agento does not answer. It cannot be used again: the next start opens a new one. Your orders go on: they run in their own terminals. `agento serve` does not start by itself, neither with the computer nor with an order.

## Options

| Option | Effect |
|---|---|
| `--port <N>` | this port instead of a free one, for example for a tunnel |
| `--no-open` | print the address and start no browser |

If no browser starts, or it has not opened the page after ten seconds, the terminal shows the address, and you open it yourself.

## From another computer

If Agento works on a computer that you reach over SSH, the page comes through a tunnel. The port has to be the same on both sides, else Agento refuses the page. Use Chrome, Edge or Firefox: they lead a name that ends in `.localhost` to the computer they run on, and other browsers may not.

```sh
ssh -L 4321:127.0.0.1:4321 you@computer
agento serve --port 4321
```

Over SSH, Agento starts no browser and prints the address. Open it in the browser of the computer you sit at. The top of the page says which computer it is about. Nobody has tried this with two real computers yet.
