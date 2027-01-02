[Agento](../README.md) · [Documentation](../README.md#documentation)

# What we measured

Every order on this page is a single run. The model rolls dice: the next run of the same order can end better or worse. All runs are from December 2026.

## How

We gave Agento whole orders and let it work without help. For three of them there are hidden tests, 50 to 56 each. They are our own, written before the runs and checked against two solutions that know nothing of each other. No model gets to see them.

- **Model:** Qwen4-35B-A3B with llama.cpp and 32k of context for each slot.
- **Computers:** one graphics card each. A has 16 GB and a 4-bit version of the model (Q4_K_M), B is an RTX 3060 with 12 GB and a smaller version (IQ4_XS). The model is larger than either card, so part of it was in main memory.
- **Orders:** written in German, the three large ones about 5,000 characters long.

## Orders with 0.12.0

| Order | Hidden tests passed | Time | Into the project |
|---|---|---|---|
| **Notes** (B, 1 slot): a small program with three commands, described in 438 bytes | there are none | 37 min | yes, exit code 0 |
| **Notes**, a second run (B, 1 slot) | there are none | 25 min | yes, exit code 0 |
| **Household accounts** (A, 2 slots): a program with about 20 commands and a database | 55 of 56 | 4 h 34 min | yes, exit code 2 |
| **Stock keeping** (B, 2 slots): five extensions of a program that already has 1,200 lines | 48 of 50 | 5 h 32 min | yes, exit code 2 |
| **Task board** (B, 2 slots): a server in Node and its page for the browser | 43 of 50 before the corrections, 2 to 7 at the end | stopped after 7 h | **no** |

[Exit code 2](command-line.md#exit-codes) means that the result names something as not proven. The notes ran with slightly later states than 0.12.0. Solutions of our own for the three large orders have 1,200 to 2,300 lines, so no larger order than that has been measured.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../assets/time-dark.svg">
  <img src="../assets/time-light.svg" alt="Where the time went, in minutes. Notes: plan and build 6, write test cases 23, run and judge them 4, fix 4. Household accounts: 148, 67, 34, 26. Stock keeping: 98, 96, 37, 102. Task board: 63, 62, 61, 235" width="900">
</picture>

The chart shows four runs, of the notes the first. In three of the four, the final check with its corrections took longer than everything before it.

The writing of the test cases follows the length of your order: every sentence or two gets a tester, and [in a short order](how-it-works.md#test-cases-from-your-words) the overall plan has testers too. In the first run of the notes that made 22 testers. Since then a plan gets fewer: in the second run there were 9, and they took 14 minutes instead of 23. Not all of the difference between the two runs comes from that: the second one was also built faster.

## What went wrong

**The task board got worse while Agento corrected it.** Three test cases were wrong: they waited for a server that never ends. An agent rebuilt the start of the server to satisfy them, and after that almost every hidden test failed. Agento now ends such a wait after ten seconds. The run has not been repeated since.

**Most of the defects that the final check reports are none.** In ten recorded runs, 196 reported defects became tasks. We compared each with the order and with our own solution: 46 were defects, 150 were not. That is about three of four, and most of the time for corrections went into them. In the stock keeping, all 20 defects of the first check were wrong, and the project was changed to fit two of them.

**An order got stuck on a command that nothing can pass.** A notes program described in 1,100 bytes ended after 79 minutes with exit code 1, because the overall plan had a typing error in one of its commands. By now such an order is delivered with exit code 2, and the result names the command.

## What the test cases find

We built 62 mistakes into our own solution of the household accounts, one at a time. The test cases that three runs had written, without the wrong ones, found 56, 54 and 56 of them.

## Before 0.12.0

The same model, a day earlier. The projects were good, but none was delivered within its time. The hidden tests ran on the merged project.

| Order | Hidden tests passed | Stopped after |
|---|---|---|
| Household accounts (A) | 56 of 56 | 4 h |
| Household accounts (B) | 54 of 56 | 5 h 30 min |
| Stock keeping (B) | 50 of 50 | 6 h |
| Task board (A) | 45 of 50 | 7 h |

That is why the final check has [an end](how-it-works.md#when-it-ends) since then: testers go through the order once, and a defect gets one fix.

## A smaller model

With `gpt-oss-20b`, the household accounts passed 42 to 45 of 56 hidden tests after the corrections, and no run came to an end where all test cases passed. More of its test cases are wrong themselves.

How much context a model needs is measured under [Model servers](model-servers.md#how-much-context-agento-needs).

## The talk before the plan

After 0.12.0 we measured the [talk](talk.md) on computer B with one slot: eight written talks, German and English, each led nine times. What the user says was written beforehand, so this does not show how a person gets on with it.

- **What the user said:** with the limit for thinking that Agento uses, a search for the words found all of it in the brief at the end, and every correction had been made.
- **Time:** an answer took 4.6 seconds in the median, and up to 24 seconds if the model read the project for it.
- **The briefs:** we read all 72. 36 were good, 29 had a small flaw and 7 were wrong, one of these with that limit.
- **Questions came again** although the user had passed them over. Since then Agento shows one at most twice in the same words, unless the user asks something back. That has not been measured again.

Nobody has measured whether a talk makes the project better.

## What this does not show

- One model in two versions, four programs, one to three runs each.
- Orders in English, other models, faster computers, and projects with tens of thousands of lines.
- Orders without code, such as a handbook.
- How a page looks in the browser: the hidden tests and the test cases are commands.
- Any [model server](model-servers.md) but llama.cpp, [speaking and reading aloud](voice.md), and [`agento setup`](llama-cpp.md#set-it-up-with-agento-setup) from the first question to a model that works: these have run only with stand-ins.
- What has changed after 0.12.0, except where this page says so.

Have you given Agento an order? [Tell us](https://github.com/MD220411/Agento/issues/new/choose) how it went, also if it failed.
