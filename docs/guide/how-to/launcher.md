# An application launcher

To search the installed applications and your own items with arrows and Return, and to calculate behind a leading `=` in the same field:

```slint
import { KeyboardFocus, Layer, LayerWindow, Shell } from "@atria/lib.slint";
import { Applications } from "@atria/applications.slint";
import { Calculator } from "@atria/calculator.slint";
import { LaunchSearch, LaunchSearchItem } from "@atria/launchsearch.slint";
import { Icons } from "@atria/icons.slint";
import { Strings } from "@atria/strings.slint";
import { ListView } from "std-widgets.slint";

export global Settings {
    // items of the config's own, ranked with the applications
    in property <[LaunchSearchItem]> projects: [
        { source: "code", id: "~/src/shell", title: "shell", detail: "~/src/shell", icon: "folder", keywords: "project", launches: 0 },
    ];
}

export component Launcher inherits LayerWindow {
    namespace: "launcher";
    layer: Layer.overlay;
    starts-hidden: true;
    escape-hides: true;
    keyboard-focus: KeyboardFocus.exclusive;
    forward-focus: field;
    background: #303030;
    width: 420px;
    height: 360px;

    property <int> cursor;
    // applications and projects, best first
    property <[LaunchSearchItem]> results: LaunchSearch.search(field.text, Settings.projects, 8);
    property <string> expression: Strings.capture("^=(.*)$", field.text);
    property <string> answer: Calculator.result(root.expression).value;

    // a fresh query at every visit
    callback hidden();
    hidden => {
        field.text = "";
        root.cursor = 0;
    }

    function launch(index: int) {
        if index >= root.results.length { return; }
        if root.results[index].source == "applications" {
            Applications.launch(root.results[index].id, "");
        } else {
            LaunchSearch.record-launch(root.results[index].source, root.results[index].id);
            debug("start", root.results[index].id);
        }
        Shell.hide("launcher");
    }

    VerticalLayout {
        padding: 6pt;
        spacing: 6pt;
        field := TextInput {
            color: white;
            edited => { root.cursor = 0; }
            key-pressed(event) => {
                if event.text == Key.DownArrow { root.cursor = min(root.cursor + 1, root.results.length - 1); return accept; }
                if event.text == Key.UpArrow { root.cursor = max(root.cursor - 1, 0); return accept; }
                if event.text == Key.Return { root.launch(root.cursor); return accept; }
                reject
            }
        }
        if root.answer != "": Text { text: "= " + root.answer; color: white; }
        ListView {
            for item[index] in root.results: Rectangle {
                height: 32px;
                background: index == root.cursor ? #505050 : transparent;
                HorizontalLayout {
                    spacing: 6px;
                    Image { width: 24px; source: Icons.icon(item.icon, 24px); }
                    Text { text: item.title; color: white; vertical-alignment: center; }
                }
                TouchArea { clicked => { root.launch(index); } }
            }
        }
    }
}
```

**Adapting it**
- To rank the installed applications for a text, call `Applications.search(text, limit)`; an empty text lists all, the most launched first.
- To add your own items (projects, bookmarks, commands), call `LaunchSearch.search(text, items, limit)` with a list of `LaunchSearchItem`, and count a start of one with `LaunchSearch.record-launch(source, id)` so it moves up. Start an application with `Applications.launch(application-id, action-id)`.
- To offer an application's actions ("New Window") on its row, find its entry with `Lists.find-application-entry(Applications.applications, [Lists.equals("id", item.id)])` (an index, -1 when there is none) and read `Applications.applications[index].actions`; start one with `Applications.launch(item.id, action.id)`. The search already keeps the list read.
- To show sections, filter the answer by `source`, one list per section: `Lists.filter-launch-search-item(root.results, [Lists.equals("source", "code")])`; the applications are the source `applications`.
- To calculate in the same field, bind `Calculator.result(expression)` and show `value` while `has-value`; read `result-attempt(expression)` for `busy` and a failure `reason`.
- To open it from a key, use a [key binding](key-binding.md): `bindsym $mod+space nop atria toggle launcher`.
- For a long result list, use a `ListView` ([a list from a service](service-list.md)).

**Traps**
- Bind the search to the field's `text` in a property, not in a handler ([`query-in-handler`](../lints.md#query-in-handler)).
- Clear the field and the cursor in [`hidden()`](window-lifecycle.md), so the next visit starts clean.

Reference: [`Applications`](../reference/library/Applications.md), [`LaunchSearch`](../reference/library/LaunchSearch.md), [`LaunchSearchItem`](../reference/library/LaunchSearchItem.md), [`Calculator`](../reference/library/Calculator.md).
