[Agento](../README.md) · [Documentation](../README.md#documentation)

# How it works

What you ask Agento to build is called an order. Every order takes the same path, in the interface as well as with [`agento task`](command-line.md):

```mermaid
flowchart TD
    U([Your input]) --> P[Planner]
    P -- overall plan --> S[Split into tasks,<br>each with its task plan]
    S -- tasks --> A[Agents<br>as many as the model servers can handle]
    S -- task plan --> T
    A -- finished task --> T[Review and test]
    T -- defects --> A
    T -- all right --> J[Merge into one project]
    J -- merged project --> W[Final check]
    P -- overall plan --> W
    W -- new tasks --> A
    W --> E([Result in your project])
```

There is one order per project at a time. When it is done, your next input begins a new one. The planner knows what the last five produced.

## 1. Planner

The planner reads your project without changing anything and writes the overall plan: what is to be built, from which parts, in which files, and what the parts share.

If your order can be understood in different ways, or says that you want to be asked first, the planner asks, and you [talk it through](talk.md) before it plans.

## 2. Split

The overall plan becomes tasks: first a shared base, then parts that need nothing but that base. Each task has its task plan, a check, the files it changes and the tasks it builds on. Added to these are commands that check the finished whole.

## 3. Agents

Each agent works on one task, in [its own copy](working-copy.md). Tasks that do not build on each other and change different files run at the same time. Each agent knows which parts the others are building and leaves their files alone. [How many agents work](model-servers.md#how-many-agents-work) depends on the model servers.

## 4. Review and test

The [checks of the project](configuration.md#checks) run first. If they are green, a reviewer reads the change and compares it with the task plan. Defects go back to the same agent until everything is right or its attempts are used up.

## 5. Merge

Finished tasks go one at a time into the merged project, a copy next to your project. If something does not fit together there, the agent that came later resolves it.

If another task has gone into the merged project since a task began, the checks run once more before the merge: on the task's changes together with the new state. Other tasks wait with their merge that long, so these checks get the next free place for commands. If a check is red there, the same agent takes the task up again. That counts as an attempt.

## 6. Final check

Agento runs the commands from the overall plan in a fresh copy. In addition, testers write test cases, and Agento runs those too.

### Test cases from your words

Testers write test cases from your order, sentence by sentence: for every command, every rule and every error case you name. They begin without having seen the project, and are told to look into it only if neither your order nor the overall plan says how it is started.

- Each tester gets one part of the order: about 250 bytes, a sentence or two. What you add after the testers began is one part, whatever its length.
- If your order is short (under 1,500 bytes; after a talk, [its brief](talk.md#the-brief) counts), the overall plan is tested as well. Each of its sections is a part with one tester.
- Testers go through your order once. After a check in which every test case that counts passes, the result is delivered.

An order begun with version 0.12.0 keeps that version's parts: its plan is cut by size, like your words.

### What counts as a defect

Agento runs the test cases and compares the results itself. If something differs, other testers, the cross-checkers, work out independently what is right. What two of them agree on counts as a defect, and defects become new tasks.

### What was fixed stays fixed

When an agent reports a defect done, Agento runs its test cases again at once, along with those that earlier fixes have already resolved. If the new fix undoes one of those, the agent reworks it. If that does not help, the fix does not go in. At the end, all test cases run once more.

### When it ends

- **One fix for each defect.** If its task ended done and its test case still fails as before, no second task is planned.
- **A failing command of the overall plan** gets a task at each final check. The command was written before there was a project and may be wrong itself. If it still fails after `attempts` checks without progress and the [tests of the project](configuration.md#checks) are green, no more tasks are planned for it.
- When only such test cases and commands are left, the result goes into your project and names them under [`Not proven:`](result.md#not-proven).

## 7. Result

Only now does everything go into your project, with a report on what was built and how you use it. Above the report is what Agento has counted itself. [Read the result](result.md) explains every line.

## Attempts, and what happens when a task fails

An agent has three attempts for a task (`attempts` in the [configuration](configuration.md#limits)).

- **The same agent again:** if it reaches the step limit, repeats the same call with the same result three times, the reviewer finds defects, or the change conflicts with another one. If another task got in ahead of it, it gets one more attempt for that, at most as many again.
- **Another agent:** if the first has used up all its attempts or given up, another one continues once with its files. This does not happen when its change undoes what an earlier fix resolved and it then gives up: the task ends there.
- **Only the reviewer still objects** on that other agent's last attempt: the change goes into the merged project anyway, the final check is told about it, and the result names the task under `Not proven:`. The same goes for a change on which the reviewer reached no verdict. If that was because the model server was away or refused the request (401 to 404), the task waits instead, and the change is reviewed when the order goes on.
- **It fails otherwise:** Agento discards the changes, and the final check plans what is still missing again, in smaller tasks.

As long as every final check finds fewer defects than the one before, the work goes on. If things do not get better for `attempts` checks, Agento pauses and says why. Enter continues, `/apply` applies the state as it is. When you add something, this count begins anew.

Test cases that still fail after their one fix do not count here. The result is delivered with them as not proven, with exit code 2. The same happens after `attempts` such checks if only commands of the overall plan are red besides, the tests of the project are green and none of its checks that count is red.
