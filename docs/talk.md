[Agento](../README.md) · [Documentation](../README.md#documentation)

# The talk before the plan

A clear order goes straight to work. If it leaves open what you want, or says that you want to be asked first, the planner asks up to three questions, usually with the answer it would choose. Then a talk begins, in which the two of you work out what is to be built. Not measured yet: whether a model asks only where an order is unclear.

## Answer, ask back, correct

Answer in your own words, typed or [spoken](voice.md#speak-instead-of-typing). Every answer leads to the next questions, as long as something important is open. You can also ask something back, correct what you said or add what nobody asked about.

- **A question that you pass over** comes at most once more in the same words, unless you ask something back. After that, Agento only says that an earlier question stays open. Ask "Which question?" if you want to see it again. A "yes" does not count for it.
- **Esc** stops an answer that takes too long. Your words stay, and what you write next goes along with them.
- **After a restart,** the talk goes on.
- **Listen instead of reading:** with [`/aloud on`](voice.md#let-agento-read-aloud) Agento reads its questions to you, one at a time.

If the planner is reading already when you find that you would rather talk first, press Esc and then say so: what you write while it works is only added to the order.

## The brief

Meanwhile Agento keeps the **brief**, a list of numbered points that begins with your own words. After every answer you see what has changed in it: `+` stands before a new point, `~` before a changed one and `-` before one that is gone or whose new text is about something else, and before a line that a new text leaves out. If a point is wrong, say so.

Examples stay word for word: a table, the lines of a file or a list of names below a line with a colon keep their lines, also without a frame of ``` around them.

<img src="../assets/talk.png" alt="A talk in the interface: the user has answered that the app is for the browser and only for them. Agento says what it has understood, shows one new and one changed point of the brief, and asks two more questions, each with the answer it would choose" width="900">

<sub>Sample data</sub>

The view `Brief` shows the whole brief, one Tab away, and below it the earlier questions that stay open.

If the model gives no usable answer, Agento puts your words into the brief as you wrote them, together with the questions they answer, and Enter still begins the work.

## Begin the work

The work begins only when you press Enter without text, never because of something you or the model said. What is still open then, the planner decides. The row below the input says in every view whether Enter begins the work at that moment, and the line above it whether the model for that is missing.

So that no Enter begins it by mistake, it does not count in the first 0.7 seconds after an answer appears, nor in a window too small to show it, nor as long as you still hold the key down since an answer or a recording. Where the system does not say when a key is let go, as on Linux and in `agento task`, a pause of 0.7 seconds counts as letting go.

From there on the brief is your order: the planner, the agents and the testers get it word for word. Of the rest of the talk, only the planner hears which questions were still open. The finished project is tested against the brief, and the log keeps it.

[How it works](how-it-works.md) says what comes next, and [Scripts and the command line](command-line.md) how the talk goes in `agento task`. How good the briefs of one model were is under [What we measured](measurements.md#the-talk-before-the-plan).
