# Documentation guidelines

How the user guide and the developer docs are written. Every page is one of four kinds, picked by what its reader is doing; a page that mixes kinds serves none of its readers well.

## The four kinds

| Kind | The reader is | Their question | atria's pages |
|---|---|---|---|
| Tutorial | learning | "teach me" | getting started, `tutorial/` |
| How-to | at work, with a goal | "how do I …?" | `how-to/`, troubleshooting, install, previewing, editor setup |
| Reference | at work, looking something up | "what exactly is …?" | `reference/`, lints, lists, window behaviour, script services, compositors |
| Explanation | thinking about it, away from the config | "why is it so?" | concepts, the decisions, architecture |

Two questions place any page, paragraph or sentence: does it inform **doing** or **knowing**, and does it serve someone **learning** or someone **at work**?

| | learning | at work |
|---|---|---|
| **doing** | tutorial | how-to |
| **knowing** | explanation | reference |

The pairs that blur most:

- **Tutorial or how-to:** in a tutorial the writer is responsible for success: one path, no choices, every step works. In a how-to the reader is: it branches ("if …, do …") and assumes the basics. A how-to can be basic, and a tutorial advanced.
- **Reference or explanation:** would the reader consult it while typing a config? Then it is reference. Would they read it after stepping away? Then it is explanation.
- **How-to or reference:** a bullet that lists fields, values, limits or timeouts is reference, whatever page it sits on. A bullet that says "to get X, do Y" is a how-to.

## Tutorials

- Say where the reader ends up, then give a visible result early and at every step: "the bar now shows …".
- Say what to expect: the exact output, the likely error, what to notice.
- The reader does the work on their own file. A finished file is a checkpoint to compare with, not the lesson.
- Explain as little as possible: a clause, then a link to the concepts. No options and no alternatives.
- It works for everyone, every time: the step configs are checked.

## How-to pages

Each page follows one template:

1. **A goal line:** what the reader gets.
2. **The snippet:** a config `atria check --deny-warnings` loads, or a marked fragment.
3. **Adapting it:** conditional imperatives, "To show only running apps, filter …", "If the service can be absent, …".
4. **Traps:** what goes wrong, and the lint that finds it.
5. **`Reference:`** the globals and elements it uses, linked.

- The title names the reader's goal, not a mechanism: "Show a call's progress and failure", not "Attempts". A noun phrase that names the result ("A dock") is fine.
- Action only. What a field means belongs in its doc comment, which the generated reference shows. Move a fact there before cutting it from a how-to.
- A "why" is a clause at most. Anything longer links to the concepts.
- A job in several parts gets ordered steps (`reserve-space.md` is the model).

## Reference

- Describe, and only describe. Warnings are allowed ("must", "never"). Instructions and opinions are not.
- Mirror the machinery: the library's files, and the five verbs (read, query, call, place, handle), so a reader who knows the verb knows which section to look in.
- One pattern per page kind (global, struct, enum, element).
- A short usage example is fine. A worked task is a how-to.
- One fact lives in one place. The doc comments are the source, the generated pages show them, and prose links to them.

## Explanation

- Talk about the subject: why it is so, what it costs, what was weighed. The concepts answer "why does a hidden window read nothing?", not only state that it doesn't.
- Bound the topic. A rule that grows into a list is reference, and steps are a how-to.
- The decision records hold the full argument. The guide gives the user-level why in a sentence or two, then links.

## Between the kinds

- Readers enter anywhere and move between kinds. Each page links its neighbours of the other kinds: tutorial to how-to, how-to to reference and concepts, reference to a how-to or an example, explanation to the decisions.
- The guide's index is sorted by need: Learn, Do, Understand, Look up.
- Improve one page at a time, one commit each. Don't add empty sections, and don't restructure top-down.
- Accuracy is checked separately: `atria check` on the snippets, the generated pages, and the docs tests. These rules are about fitting the reader.
