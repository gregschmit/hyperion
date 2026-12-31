//! What the pages show.

mod lists;

use chrono::{DateTime, FixedOffset};
use m8r::views::{duration, gb, markdown::render, run_times, RunTimes};

/// What a link to a web address has after the address: it opens in a new window.
const NEW: &str = " target=\"_blank\" rel=\"noopener noreferrer\"";

#[test]
fn what_a_run_printed_shows_as_markdown() {
    let page = render(
        "# Review\n\nSome **bold**, `code` and ~~gone~~.\n\n- [x] done\n- open\n\n\
         | a | b |\n|---|---|\n| 1 | 2 |\n\n```rust\nlet a = \"<b>\";\n```\n",
    );
    assert_eq!(
        page,
        "<h1>Review</h1>\n\
         <p>Some <strong>bold</strong>, <code>code</code> and <del>gone</del>.</p>\n\
         <ul>\n<li><input disabled=\"\" type=\"checkbox\" checked=\"\"/>\ndone</li>\n\
         <li>open</li>\n</ul>\n\
         <div class=\"scroll\"><table><thead><tr>\
         <th><span class=\"word\">a</span></th><th><span class=\"word\">b</span></th>\
         </tr></thead><tbody>\n\
         <tr><td><span class=\"word\">1</span></td><td><span class=\"word\">2</span></td></tr>\n\
         </tbody></table>\n</div>\n\
         <pre><code class=\"language-rust\">let a = \"&lt;b&gt;\";\n</code></pre>\n"
    );
    // What a command prints isn't always markdown: its lines stay lines.
    assert_eq!(
        render("step 1\nstep 2\n\ndone"),
        "<p>step 1<br />\nstep 2</p>\n<p>done</p>\n"
    );
    assert_eq!(render(""), "");
}

#[test]
fn a_table_is_in_a_box_that_scrolls_and_its_words_are_each_in_a_box_that_stays_whole() {
    assert_eq!(
        render(
            "| MR | Why |\n|---|---|\n\
             | [!12](https://e.example/12) | DOM-only `pull --ff-only` a<b>c |\n\ntext-safe"
        ),
        // A word is what's between two spaces: in a link, in code, and when it came in parts,
        // as one with HTML in it does. Outside a table, a line breaks where the browser likes.
        format!(
            "<div class=\"scroll\"><table><thead><tr>\
             <th><span class=\"word\">MR</span></th><th><span class=\"word\">Why</span></th>\
             </tr></thead><tbody>\n<tr>\
             <td><a href=\"https://e.example/12\"{NEW}><span class=\"word\">!12</span></a></td>\
             <td><span class=\"word\">DOM-only</span> \
             <code><span class=\"word\">pull</span> <span class=\"word\">--ff-only</span></code> \
             <span class=\"word\">a&lt;b&gt;c</span></td>\
             </tr>\n</tbody></table>\n</div>\n\
             <p>text-safe</p>\n"
        )
    );
}

#[test]
fn a_bare_web_address_is_a_link_to_itself() {
    // What ends the sentence or closes the brackets around it isn't part of it, and brackets
    // of its own are. Part of a word is no address, and nor is the start of one alone.
    assert_eq!(
        render(
            "See https://example.com/a_b?c=1&d=2. (Or http://e.example/x_(y)), and \
             [https://e.example/z]; not xhttp://no.example, https:// or https://<host>/."
        ),
        format!(
            "<p>See <a href=\"https://example.com/a_b?c=1&amp;d=2\"{NEW}>\
             https://example.com/a_b?c=1&amp;d=2</a>. \
             (Or <a href=\"http://e.example/x_(y)\"{NEW}>http://e.example/x_(y)</a>), and \
             [<a href=\"https://e.example/z\"{NEW}>https://e.example/z</a>]; \
             not xhttp://no.example, https:// or https://&lt;host&gt;/.</p>\n"
        )
    );
    // Not where it's a link's text, and not in code.
    assert_eq!(
        render(
            "[https://a.example](https://b.example) <https://c.example> `https://d.example`\n\n\
             ```\nhttps://e.example\n```\n"
        ),
        format!(
            "<p><a href=\"https://b.example\"{NEW}>https://a.example</a> \
             <a href=\"https://c.example\"{NEW}>https://c.example</a> \
             <code>https://d.example</code></p>\n\
             <pre><code>https://e.example\n</code></pre>\n"
        )
    );
    // In HTML, which shows as text, and in a table's cell, where it's a word.
    assert_eq!(
        render("<a href=\"https://f.example/?q=1\">f</a>"),
        format!(
            "<p>&lt;a href=\"<a href=\"https://f.example/?q=1\"{NEW}>https://f.example/?q=1</a>\
             \"&gt;f&lt;/a&gt;</p>\n"
        )
    );
    assert!(
        render("| a |\n|---|\n| at https://g.example/a-b |").contains(&format!(
            "<td><span class=\"word\">at</span> <a href=\"https://g.example/a-b\"{NEW}>\
             <span class=\"word\">https://g.example/a-b</span></a></td>"
        )),
        "{}",
        render("| a |\n|---|\n| at https://g.example/a-b |")
    );
}

#[test]
fn a_note_of_githubs_kind_has_its_kind_as_its_class() {
    assert_eq!(
        render("> [!WARNING]\n> Mind the gap.\n\n> [!NOTE]\n> One more.\n\n> A plain quote."),
        "<blockquote class=\"markdown-alert-warning\">\n<p>Mind the gap.</p>\n</blockquote>\n\
         <blockquote class=\"markdown-alert-note\">\n<p>One more.</p>\n</blockquote>\n\
         <blockquote>\n<p>A plain quote.</p>\n</blockquote>\n"
    );
}

#[test]
fn a_footnote_has_a_number_and_a_name_that_nothing_else_on_the_page_has() {
    assert_eq!(
        // `output-raw` is the name of a tab on the run's page.
        render(
            "A claim.[^1] One more.[^output-raw] None: [^none].\n\n\
             [^1]: See https://example.com/source.\n\n[^output-raw]: Because."
        ),
        // The link to a footnote stays in this window: it goes to a place on this page.
        format!(
            "<p>A claim.<sup class=\"footnote-reference\"><a href=\"#footnote-1\">1</a></sup> \
             One more.<sup class=\"footnote-reference\">\
             <a href=\"#footnote-output-raw\">2</a></sup> \
             None: [^none].</p>\n\
             <div class=\"footnote-definition\" id=\"footnote-1\">\
             <sup class=\"footnote-definition-label\">1</sup>\n\
             <p>See <a href=\"https://example.com/source\"{NEW}>https://example.com/source</a>.\
             </p>\n\
             </div>\n\
             <div class=\"footnote-definition\" id=\"footnote-output-raw\">\
             <sup class=\"footnote-definition-label\">2</sup>\n\
             <p>Because.</p>\n\
             </div>\n"
        )
    );
}

#[test]
fn html_in_what_a_run_printed_is_text() {
    // In a line, and as a block. An agent may have read a hostile issue before it wrote this.
    assert_eq!(
        render("Hello <b onclick=\"x()\">there</b> <script>alert(1)</script> <!-- c -->"),
        "<p>Hello &lt;b onclick=\"x()\"&gt;there&lt;/b&gt; \
         &lt;script&gt;alert(1)&lt;/script&gt; &lt;!-- c --&gt;</p>\n"
    );
    assert_eq!(
        render("<script>\nalert(1)\n</script>\n\nAfter."),
        "<pre><code>&lt;script&gt;\nalert(1)\n&lt;/script&gt;\n</code></pre>\n<p>After.</p>\n"
    );
    // A block of it that isn't a part that folds, though it names one.
    assert_eq!(
        render("<div>\n<details>\n</div>"),
        "<pre><code>&lt;div&gt;\n&lt;details&gt;\n&lt;/div&gt;</code></pre>\n"
    );
    assert_eq!(
        render("<!--\n<details>\n-->"),
        "<pre><code>&lt;!--\n&lt;details&gt;\n--&gt;</code></pre>\n"
    );
}

#[test]
fn a_part_that_folds_is_details_with_a_summary_as_on_github() {
    // Each tag is a block of its own, as a review has them.
    assert_eq!(
        render(
            "Good.\n\n<details>\n\n<summary>Code Review: 1a2b3c</summary>\n\n\
             ## Findings\n\n- *one*\n\n</details>\n\nAfter."
        ),
        "<p>Good.</p>\n\
         <details>\n<summary>Code Review: 1a2b3c</summary>\n\
         <h2>Findings</h2>\n<ul>\n<li><em>one</em></li>\n</ul>\n\
         </details>\n\
         <p>After.</p>\n"
    );
    // All in one block, which has no markdown. One that says `open` starts open, and the
    // letters' case doesn't count.
    assert_eq!(
        render("<DETAILS open ><Summary>More</Summary >\none\ntwo\n</details>\nAfter."),
        "<details open>\n<summary>More</summary>\n\
         <p>one<br />\ntwo</p>\n</details>\n<p>After.</p>\n"
    );
    // The first line may be markdown, and a fold may be in a fold.
    assert_eq!(
        render(
            "<details>\n\n<summary>\n\n### Out\n\n</summary>\n\n\
             <details>\n<summary>In</summary>\n\nDeep.\n\n</details>\n\n</details>"
        ),
        "<details>\n<summary>\n<h3>Out</h3>\n</summary>\n\
         <details>\n<summary>In</summary>\n<p>Deep.</p>\n</details>\n\
         </details>\n"
    );
}

#[test]
fn only_the_tags_of_a_fold_get_to_the_page_and_nothing_that_the_text_put_in_them() {
    // A tag that says more than `open` is text, and so is the end that then has no start.
    let page = render(
        "<details ontoggle=\"alert(1)\">\n<summary onclick=\"x()\">T</summary>\n\n\
         body\n\n</details>",
    );
    assert!(
        !page.contains("<details") && !page.contains("<summary"),
        "{page}"
    );
    assert!(
        page.contains("&lt;details ontoggle=\"alert(1)\"&gt;"),
        "{page}"
    );
    assert!(
        page.contains("<pre><code>&lt;/details&gt;</code></pre>"),
        "{page}"
    );
    // Other HTML in a fold is text.
    assert_eq!(
        render("<details>\n<summary><b>T</b> <script>alert(1)</script></summary>\n\nBody."),
        "<details>\n\
         <summary>&lt;b&gt;T&lt;/b&gt; &lt;script&gt;alert(1)&lt;/script&gt;</summary>\n\
         <p>Body.</p>\n</details>\n"
    );
    // In a line, the tags are text: a fold starts a line.
    assert_eq!(
        render("A <details> b <summary>c</summary> </details>."),
        "<p>A &lt;details&gt; b &lt;summary&gt;c&lt;/summary&gt; &lt;/details&gt;.</p>\n"
    );
    // A text that's full of `<` is read once.
    let long = format!("<details>\n{}>", "<".repeat(200_000));
    assert!(render(&long).starts_with("<details>\n<p>&lt;&lt;"));
}

#[test]
fn the_pages_html_is_whole_whatever_the_folds_in_the_text_are() {
    // A fold that the text leaves open ends with the text, and its first line with it.
    assert_eq!(
        render("<details>\n<summary>Never"),
        "<details>\n<summary>Never</summary>\n</details>\n"
    );
    // One that starts in a quote ends with the quote. Its end after the quote is then text.
    assert_eq!(
        render("> <details>\n> <summary>Q</summary>\n>\n> In.\n\n</details>\n\nOut."),
        "<blockquote>\n<details>\n<summary>Q</summary>\n<p>In.</p>\n</details>\n\
         </blockquote>\n\
         <pre><code>&lt;/details&gt;\n</code></pre>\n<p>Out.</p>\n"
    );
    // An end in a quote doesn't end a fold that started outside it.
    assert_eq!(
        render("<details>\n\n> </details>\n\nStill in."),
        "<details>\n<blockquote>\n<pre><code>&lt;/details&gt;\n</code></pre>\n\
         </blockquote>\n<p>Still in.</p>\n</details>\n"
    );
    // An end with no start, and a first line with no fold or after the first.
    assert_eq!(
        render("</details>\n\n<summary>S</summary>"),
        "<pre><code>&lt;/details&gt;\n</code></pre>\n\
         <pre><code>&lt;summary&gt;S&lt;/summary&gt;</code></pre>\n"
    );
    assert_eq!(
        render("<details>\n<summary>A</summary>\n<summary>B</summary>\n</details>"),
        "<details>\n<summary>A</summary>\n\
         <p>&lt;summary&gt;B&lt;/summary&gt;</p>\n</details>\n"
    );
    // A fold in an item of a list stays in it.
    let page = render("- item\n\n  <details>\n  <summary>I</summary>\n\n  in\n- next");
    assert!(
        page.contains("<details>\n<summary>I</summary>\n<p>in</p>\n</details>\n</li>"),
        "{page}"
    );
}

#[test]
fn a_link_goes_to_a_web_address_in_a_new_window_or_to_a_mail_address_or_it_is_text() {
    assert_eq!(
        render(
            "[ok](https://example.com/a?b=1&c=2 \"T\") <https://example.com> <me@example.com> \
             [mail](mailto:a@b.c)"
        ),
        // A web address opens in a new window. A mail address opens no page.
        format!(
            "<p><a href=\"https://example.com/a?b=1&amp;c=2\" title=\"T\"{NEW}>ok</a> \
             <a href=\"https://example.com\"{NEW}>https://example.com</a> \
             <a href=\"mailto:me@example.com\">me@example.com</a> \
             <a href=\"mailto:a@b.c\">mail</a></p>\n"
        )
    );
    // Nothing that a browser would run, and no path on m8r itself: only the words stay.
    assert_eq!(
        render(
            "[bad](javascript:alert(1)) [JS](JaVaScRiPt:alert(1)) [rel](/agent_tasks/1/remove) \
             [data](data:text/html,<script>alert(1)</script>) [ref]\n\n[ref]: vbscript:msgbox(1)"
        ),
        "<p>bad JS rel data ref</p>\n"
    );
    // A quote in an address can't end the attribute that holds it.
    assert_eq!(
        render("[x](https://e.example/\"onmouseover=\"alert(1))"),
        format!("<p><a href=\"https://e.example/%22onmouseover=%22alert(1)\"{NEW}>x</a></p>\n")
    );
    assert_eq!(
        render("[x](HTTPS://e.example \"a\\\"b>\")"),
        format!("<p><a href=\"HTTPS://e.example\" title=\"a&quot;b&gt;\"{NEW}>x</a></p>\n")
    );
}

#[test]
fn a_picture_is_a_link_so_the_page_loads_nothing_from_elsewhere() {
    let page = render(
        "![chart](https://evil.example/x.png?leak=1) ![](https://e.example/x.png) \
         ![x](javascript:alert(1)) [![Build](https://img.example/b.svg)](https://ci.example/run)",
    );
    assert!(!page.contains("<img"), "{page}");
    assert_eq!(
        page,
        // Its description is the link's text, or where it goes if it has none. One that goes
        // nowhere safe is its description alone, and one inside a link is that link's text.
        format!(
            "<p><a href=\"https://evil.example/x.png?leak=1\"{NEW}>chart</a> \
             <a href=\"https://e.example/x.png\"{NEW}>https://e.example/x.png</a> \
             x <a href=\"https://ci.example/run\"{NEW}>Build</a></p>\n"
        )
    );
}

/// A moment on a clock that's six hours behind UTC, as a run's row has it.
fn at(time: &str) -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339(&format!("{time}-06:00")).unwrap()
}

/// What the list shows of a run's times: when it ran, for how long, and when it was created
/// if it waited long.
fn shown(created: &str, started: Option<&str>, finished: Option<&str>) -> (String, String, String) {
    let RunTimes {
        times,
        duration,
        waited_since,
    } = run_times(at(created), started.map(at), finished.map(at));
    (times, duration, waited_since)
}

fn all(times: &str, duration: &str, waited_since: &str) -> (String, String, String) {
    (
        times.to_string(),
        duration.to_string(),
        waited_since.to_string(),
    )
}

#[test]
fn a_duration_is_in_the_units_that_say_it() {
    for (seconds, words) in [
        (0, "0 s"),
        (59, "59 s"),
        (60, "1 min"),
        (899, "14 min"),
        (3600, "1 h"),
        (3900, "1 h 5 min"),
        (7199, "1 h 59 min"),
        // Two clocks that disagree can't make a run end before it starts.
        (-5, "0 s"),
    ] {
        assert_eq!(duration(chrono::Duration::seconds(seconds)), words);
    }
}

#[test]
fn memory_is_in_gb_with_a_tenth_where_it_isnt_whole() {
    const GB: u64 = 1024 * 1024 * 1024;
    for (bytes, words) in [
        (10 * GB, "10 GB"),
        (GB, "1 GB"),
        (99_999 * GB, "99999 GB"),
        (10 * GB + GB / 2, "10.5 GB"),
        // 62.5% of a system that has a little less than 16 GB.
        (10_430_919_680, "9.7 GB"),
        (10 * GB - 1, "10 GB"),
        (GB / 10, "0.1 GB"),
        (0, "0 GB"),
        (u64::MAX, "17179869184 GB"),
    ] {
        assert_eq!(gb(bytes), words, "{bytes}");
    }
}

#[test]
fn a_runs_times_are_one_line_with_the_day_once() {
    // It waits: all that's known is when it was created.
    assert_eq!(
        shown("2026-11-23T09:00:10", None, None),
        all("created at 2026-11-23 09:00", "", "")
    );
    // It runs. A tick started it within a minute, so when it was created says nothing more.
    assert_eq!(
        shown("2026-11-23T09:00:10", Some("2026-11-23T09:01:00"), None),
        all("started at 2026-11-23 09:01", "", "")
    );
    // It's over: when it ran, with the day once, and how long that took.
    assert_eq!(
        shown(
            "2026-11-23T09:00:10",
            Some("2026-11-23T09:01:00"),
            Some("2026-11-23T09:15:30")
        ),
        all("2026-11-23 09:01 – 09:15", "14 min", "")
    );
    // It ended on another day, so that day shows too.
    assert_eq!(
        shown(
            "2026-11-23T23:50:00",
            Some("2026-11-23T23:50:05"),
            Some("2026-11-24T00:55:05")
        ),
        all("2026-11-23 23:50 – 2026-11-24 00:55", "1 h 5 min", "")
    );
}

#[test]
fn a_run_that_waited_long_says_when_it_was_created() {
    // Two minutes is long: another task's runs were in the way.
    assert_eq!(
        shown(
            "2026-11-23T08:40:00",
            Some("2026-11-23T09:01:00"),
            Some("2026-11-23T09:15:00")
        ),
        all("2026-11-23 09:01 – 09:15", "14 min", "08:40")
    );
    assert_eq!(
        shown("2026-11-23T08:58:59", Some("2026-11-23T09:01:00"), None),
        all("started at 2026-11-23 09:01", "", "08:58")
    );
    assert_eq!(
        shown("2026-11-23T08:59:01", Some("2026-11-23T09:01:00"), None).2,
        ""
    );
    // Its day shows only if that isn't the day that the run started on.
    assert_eq!(
        shown("2026-11-22T23:58:00", Some("2026-11-23T00:30:00"), None).2,
        "2026-11-22 23:58"
    );
    // A run that fails before it starts has no time that it ran for.
    assert_eq!(
        shown("2026-11-23T09:00:00", None, Some("2026-11-23T09:00:20")),
        all("finished at 2026-11-23 09:00", "", "")
    );
    assert_eq!(
        shown("2026-11-23T08:00:00", None, Some("2026-11-23T09:00:20")),
        all("finished at 2026-11-23 09:00", "", "08:00")
    );
}
