# Security

Agento runs commands that a language model has written. What protects your computer from them:

| | The commands see | Network |
|---|---|---|
| Podman or Docker | only the working copy of the project | off, unless you turn it on |
| Bubblewrap, on Linux | your files, without known places for keys, your configuration of Agento and the logs of your orders; they write only to the work folder | off, unless you turn it on |
| none of these | everything that your user account can reach | on |

[Containers](../docs/containers.md) describes this in detail. Agento keeps a [log of your last orders](../docs/working-copy.md#the-log-of-an-order) on your computer, with parts of your files in it; the page says where, how long, and how to delete it. `agento serve` shows [all your projects in the browser](../docs/browser.md):

- **What it shows:** names and folders of your projects, your orders, tasks, notes and reports, and what each agent has done. That has parts of your files in it and what commands have printed, also from a file such as `.env`, or from outside the project where commands can read there. The keys and passwords in your configuration are left out, and as long as that cannot be read, so is all that models or you have written; [what it does not know](../docs/browser.md#who-can-read-it) stands there. Everything is shown as text and nothing of it runs. It changes nothing.
- **Who can reach it:** only programs on this computer, because it listens on `127.0.0.1` and `::1` alone. Of these, only the page that opens the address from your terminal can read it. That address works once, and its name is new with each start. The page shows only what this Agento has proved to come from it.
- **How to end it:** Ctrl+C in its terminal. It never starts by itself.

A way around one of these limits is a security problem, and so is a project that makes Agento run something when you only open it, or that gets your keys or files to a [server you have not allowed](../docs/model-servers.md#a-server-on-the-internet).

## Report a problem

Open an [issue](https://github.com/MD220411/Agento/issues/new/choose) that names the version and which of these limits does not hold. There is no private way to report at the moment and everybody can read the issue, so please leave out how to use the gap, and your own keys and files.

Only the newest version gets fixes. `agento update` installs it.
