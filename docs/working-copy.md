[Agento](../README.md) · [Documentation](../README.md#documentation)

# Your project and the copies

The agents do not work in your project. First a copy of it is made, the merged project, and each agent in turn gets its own copy of that. You can keep working in the meantime.

Your project gets the result entirely or not at all. If the delivery fails, for example because another program has locked a file, Agento takes back what was already written.

## What happens at the end

- **Done:** After the final check, all changes go into your project at once, uncommitted, as if made by hand. If you changed the same file in a different place, both are kept. Agento then checks the whole once more together with your changes: the commands and the test cases run again, and a test case that fails now is fixed before the result goes in.
- **Same place changed:** Your project stays as it is, and an agent merges the two versions. After that it is checked again. If your project has a folder where the result has a new file, or a file where the result has a folder, yours stays, and the agent looks for another name.
- **Paused or stuck:** Your project stays as it is. Enter continues the work, `/apply` applies the state so far, `/undo` discards it.

## After a restart

Everything is on disk: overall plan, tasks, copies and the agents' conversations. If something was unfinished when Agento quit, Enter continues from there at the next start. What each agent has done is still there to look at, see [the log](#the-log-of-an-order).

An Agento that is just ending may hold the copy a moment longer. The next one waits for it up to 5 seconds and then says that it is still in use. Nothing is lost: Enter or `agento run` goes on once the copy is free.

If you have deleted the copy of an open order, such as to make room on the disk, the tasks that were done are gone with it. The order says so and does not go on. `/undo` discards it, and your project stays as it is.

Only one Agento works on a project at a time. A second window in the same folder does not open. Different projects can run at the same time, but each window counts the slots of the model server for itself.

## The log of an order

While an order runs, Agento writes down what the terminal can show of it: the stages and tasks, and of each agent its thoughts, words and calls with what came back. After a restart the interface shows it again, and `/export` has it too. This log is a file on your computer, in the folder `events` of [Agento's data](#where-the-data-is), and is sent to nobody.

- **What is in it:** parts of your files, commands and their output. That goes for everything an agent reads, also files that Git ignores, such as `.env` with your passwords, and [protected files](configuration.md#protected-files), which are only safe from changes. A text of more than 4 KB keeps its beginning and its end and says how long it was; of a long edit only the lines that differ are kept. Agento itself writes no keys, headers or passwords of your model servers into it, nor what the setup asks and writes. But an agent can read your `agento.toml`, and a command can print a key: then it is in the log like all else. Your own words, typed or [spoken](voice.md), are not taken down as such, but what an agent or Agento quotes of them is, such as a part of the order that has no test case yet.
- **Who can read it:** on Linux only your user account, and the same goes for the copy that `/export` saves in your project. Commands in a [container](containers.md) or behind Bubblewrap do not see the folder. Without either they can reach it like all your other files. [`agento serve`](browser.md#who-can-read-it) shows it in your browser, and in no other, without the keys that it knows.
- **How long it stays:** the logs of the last ten orders of a project, at most 200 MB together. An older one is deleted when the next order begins. From 64 MB on, a log takes down only the stages, tasks and notes.
- **How to delete it:** [`agento clean`](command-line.md#agento-clean) deletes all logs of the project but that of an open order. You can also delete the files yourself; no order needs them. If you delete that of an order at work, Agento begins a new one with what comes after.

If the folder cannot be written, Agento says so once, and the order goes on without the log. If the disk is full, the order stops, because Agento can no longer note what is done; nothing of the work is lost, and `agento run` or Enter continues it once there is room. Where lines are missing, the agent's log in the interface says so. If another program holds the file just when you look, Agento names it and tries again the next time you look.

## Ignored files

- **Folders** such as `node_modules` or `build` are not part of the result: what an agent creates there stays in its copy. On Linux the agent gets existing package folders along with its copy. On Windows it has to install them again.
- **Single files** up to 1 MB, such as `.env`, are included in the copy. If there are more than 5,000 of them or 200 MB, the copies do not have them all, and Agento says how many are missing. What an agent writes into them itself reaches your project. What its commands do to them does not, such as a test that empties a database.
- **Other data files** that were there before, such as `data.json`: if commands have changed or deleted them, the agent has to say first whether that is meant.

## When there is no copy

Agento works directly in the project, without a copy,

- when there is no Git on the computer (the project itself does not have to be a repository),
- when the project contains submodules or further repositories,
- from 50,000 files or 1 GB.

It says so at startup. Then one task runs after the other, and every change is in the project immediately. Here too the order continues after a restart, but `/undo` cannot undo changes, and there is no reviewer for single tasks. No test case can run either, so the result always counts as not proven.

A copy is not a protection: it keeps the agents' work apart. A [container](containers.md) protects the computer from their commands.

## Where the data is

| | Linux | Windows |
|---|---|---|
| Copies, orders, conversations, [logs](#the-log-of-an-order), measurements, the llama.cpp and the models from `agento setup` | `~/.local/share/agento` | `%LOCALAPPDATA%\agento` |
| Your own [configuration](configuration.md), `server.log` | `~/.config/agento` | `%APPDATA%\agento` |

You can delete the data at any time as long as Agento is not running. Open orders are lost when you do, and so are the llama.cpp and the models from [`agento setup`](llama-cpp.md#set-it-up-with-agento-setup), which gets them again. Each model lies in its own folder under `models` there, up to 33 GB; if you no longer want it, delete that folder, and `agento setup` lets you choose another one. [`agento clean`](command-line.md#agento-clean) deletes only what no open work needs.
