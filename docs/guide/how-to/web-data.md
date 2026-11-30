# Data from the web

To show what a web service answers, as typed values, fetched again while a window shows them:

```slint
import { LayerWindow } from "@atria/lib.slint";

export struct Day { day: string, high: float, low: float }

// curl fetches, jq turns the answer into one JSON line whose keys fill the properties
export global Weather {
    out property <[string]> script: ["sh", "-c", "curl -fsS 'https://api.open-meteo.com/v1/forecast?latitude=52.52&longitude=13.41&current=temperature_2m&daily=temperature_2m_max,temperature_2m_min&forecast_days=3&timezone=auto' | jq -c '{now: .current.temperature_2m, days: [.daily | range(0; .time | length) as $i | {day: .time[$i], high: .temperature_2m_max[$i], low: .temperature_2m_min[$i]}]}'"];
    out property <duration> script-interval: 1800s;
    in property <bool> available;
    in property <float> now;
    in property <[Day]> days;
}

export component Bar inherits LayerWindow {
    namespace: "weather";
    anchors: { top: true, right: true };
    background: #202020;

    HorizontalLayout {
        padding: 6pt;
        spacing: 12pt;
        Text { text: Weather.available ? @tr("{}°", round(Weather.now)) : "–"; color: white; }
        for day in Weather.days: Text {
            text: @tr("{} {}°/{}°", day.day, round(day.high), round(day.low));
            color: #b0b0b0;
        }
    }
}
```

**Adapting it**

- To show another service's answer, change the jq program: each key of the object it prints fills the property of the same name, an object fills a struct, and an array of objects an array of structs ([lines out](../script-services.md#lines-out)).
- To use an API key, keep it off the command line, which `ps` shows to every user: put `header = "Authorization: Bearer …"` (or the whole `url = "…"`) into a file only you can read, and pass it with `curl --config "$HOME/.config/atria/weather.curl"`.
- To show a picture from the web, download it into the cache and print its path: `curl -fsS -o "${XDG_CACHE_HOME:-$HOME/.cache}/atria/icon.png" "$url"`, then a `string` property with that path, shown with `Images.contain`.
- To show the last answer while offline or while the request runs, print the cached line first: `f=${XDG_CACHE_HOME:-$HOME/.cache}/atria/weather.json; cat "$f" 2>/dev/null; curl … | jq -c … | tee "$f"`.

**Traps**

- `curl` and `jq` must be installed; without them nothing is printed and the values stay empty. Run the `script` command in a terminal to see why.
- Without `-f`, curl hands an HTTP error page to jq, which then fails on HTML.
- The program runs only while a window that counts shows the values, at each multiple of `script-interval`; until its first line the values are empty, unless it prints the cached line first.
- Every line wakes the shell: an interval of minutes, not seconds.

Reference: [script services](../script-services.md), [`Images`](../reference/library/Images.md).
