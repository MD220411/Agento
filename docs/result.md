[Agento](../README.md) · [Documentation](../README.md#documentation)

# Read the result

At the end of an order, two things stand below each other: what Agento has counted itself, and the report of the models on what was built.

<img src="../assets/result.png" alt="The end of an order: at the final check, the diagram says not proven. Below it, 47 test cases passed and one fails. That one is named under Not proven, one line says what is not covered, and then comes the report" width="900">

<sub>Sample data</sub>

The counts and the frame are Agento's own. The titles in quotes come from the testers and the planner, and [what an agent said](#what-the-agents-said) comes from that agent. The test cases come from the model as well, so a number of passed test cases says how much was tried, not that nothing is wrong. [What we measured](measurements.md) shows how far that carries. In the interface, every reason behind `Not proven:` and `Not guaranteed:` has a row of its own. The log also has the changed files and how long each stage took.

```
Test cases: 205 passed (24 confirmed by a cross-checker); set aside: 12 dropped, 7 doubted; 4 rewritten by cross-checkers. Testers went through the order once.
Not proven: 1 task landed without a reviewer's consent: "Import".
Not covered: no other testers looked after the first ones found defects.
```

If a test case still fails after its one fix, nobody draws a conclusion any more, and the report is what the last tasks said about their own work. In the picture, one of them says that the test case asks for more than the order. Which of the two is right, you decide.

## Test cases

| Word | Meaning |
|---|---|
| passed | the merged project passes them |
| confirmed | those of them that were defects which a cross-checker confirmed and a fix resolved. Cross-checkers are other testers, who [work out what is right](how-it-works.md#what-counts-as-a-defect) |
| fail | they still fail |
| not run | they have not run since the order or your project changed |
| dropped | they failed, but a cross-checker expected what the project does, or the shell cannot read the script. They do not run again |
| doubted | they failed, and nobody agreed or answered. They get no fix, but run again at every final check and count again as soon as they pass. They do not decide the exit code |
| rewritten | they now expect what the cross-checkers worked out instead of what their tester wrote |

A test case that expects nothing is not counted. The last sentence says how often testers went through the whole order. It is left out while a part of the order is open that no tester went through.

## Not proven

What stands between the result and a proof. With this line, `agento task` ends with [exit code 2](command-line.md#exit-codes).

- Commands of the overall plan that failed in the last check.
- Test cases that fail: those whose one fix changed nothing, and those of a result applied with `/apply`.
- Test cases that did not run.
- A result applied with `/apply`. The counts are then those of the last check.
- A project [without a copy](working-copy.md#when-there-is-no-copy), where no test case can run.
- No test case that passed.
- A part of the order that no tester went through.
- A task whose change went in without a reviewer's consent.

If your project changes while the order runs, the test cases run on both together before the result goes in, and one that fails then is a defect like any other. Until they have run, `agento status` says that the test cases have not run since your project changed.

## Not guaranteed

Which model worked below the minimum, and in what: it did not pass [the test](probe.md#how-well-the-model-works) for its role, or has less than 16384 tokens of [context](model-servers.md#how-much-context-agento-needs). Agento works with it all the same, and the line does not change the exit code. Without a measurement, Agento cannot say anything about the role.

## Not covered

What no test case shows and nobody looked at. It does not count against the result.

- Test cases that expect nothing.
- No other testers looked after the first ones found defects. Where one pass finds something, another often finds more.
- Parts of the order without a test case that counts, because the testers wrote none for them or all of theirs were set aside.
- Scripts of testers that Agento could not use as written.
- Tasks that failed or were left out and did not go in. One that failed before the last round is named only if later tasks lack one of the files that it planned or changed, and none of them corrects the same test case.
- A review that is switched off.

## What the agents said

If a test case still fails although a task was to fix it, the last lines before the report say what the agent of that task reported, shortened to 300 characters:

```
- "The sum is wrong" and 2 more still fail after "Correct the sum". Its agent said: The script of the test uses an account that it never creates.
```

Often this is why nobody can make the test case pass. It is the word of the agent, and Agento has not checked it. One line stands for all test cases that the task was to fix. From four tasks on, the lines are shorter, and after five a last line counts the other tasks. A task that did not go in is named with the reason for that.
