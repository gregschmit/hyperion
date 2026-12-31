//! What an agent has printed so far, for a page to show while the agent works, and for the
//! report when it ends.
//!
//! m8r starts each tool so that it prints a stream: one JSON object to a line, for each
//! thing that the agent says and does as it does it. m8r reads a stream, so that the page
//! shows the agent's steps as they come, and so that the report is the answer and not the
//! lines of JSON. Each tool has a stream of its own kind, and its first line says the tool's
//! name for the talk, which a session's next turn takes up. What isn't a stream is text: a
//! tool that failed before it began says why in words.
//!
//! Claude Code's stream has what the agent says in parts, a few words to a line, as it
//! writes them. Then the whole of it follows in a line of its own, which takes the place of
//! the parts. agy's has the parts alone. So a page can show those agents as they write.

use std::{
    collections::HashSet,
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::Path,
};

use serde_json::Value;

use crate::models::agents::Tool;

/// How much m8r reads of a file: its end. A stream has everything that a tool gave the agent
/// too, so it gets long.
pub(crate) const END_BYTES: u64 = 4 * 1024 * 1024;
/// How much m8r reads of a long file's start, to see what the file is. A stream's first line
/// names every tool that the agent has.
pub(crate) const START_BYTES: u64 = 1024 * 1024;
/// What stands for the steps that m8r left out, before the ones that it kept.
pub(crate) const EARLIER: &str = "*The steps before these are left out.*";
/// How much m8r reads of what an agent printed that's no stream.
const TEXT_BYTES: u64 = 1024 * 1024;
/// How many of a stream's steps m8r keeps: the latest ones.
const STEPS: usize = 200;
/// How much of a tool's input a step shows.
const INPUT_CHARS: usize = 300;

/// What a command has printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Printed {
    /// Text: the end of it, if it's long.
    Text(String),
    Stream(Stream),
}

/// One thing that an agent did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// What it said, which is markdown.
    Said(String),
    /// A tool that it used, and the tool's input in one line.
    Used { tool: String, input: String },
}

/// What a stream says so far.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stream {
    /// The agent's own steps, the oldest first. Those of the agents that it started for a
    /// part of its work aren't here: its own step says that it started them.
    pub steps: Vec<Step>,
    /// Whether there were steps before these, which m8r left out.
    pub earlier: bool,
    /// The agent's answer, once it has ended.
    pub result: Option<String>,
}

impl Printed {
    /// Read what an agent printed: a stream, if its first line starts one of a tool's.
    #[must_use]
    pub fn read(printed: &str) -> Self {
        let mut lines = printed.lines();
        let Some(tool) = lines.next().and_then(starts_stream) else {
            return Self::Text(printed.to_string());
        };
        Self::Stream(Stream::of(tool, lines, false))
    }

    /// Read the file that an agent prints to: all of it, or of a long one, its end. None
    /// when the file isn't there, or has nothing yet.
    #[must_use]
    pub fn read_file(path: &Path) -> Option<Self> {
        let mut file = File::open(path).ok()?;
        let size = file.metadata().ok()?.len();
        if size == 0 {
            return None;
        }
        if size <= END_BYTES {
            return Some(Self::read(&text(&mut file, size)));
        }
        // The first line says what the file is. Then the end, from the start of a line.
        let start = text(&mut file, START_BYTES);
        let stream = start.lines().next().and_then(starts_stream);
        file.seek(SeekFrom::Start(size - END_BYTES)).ok()?;
        let end = text(&mut file, END_BYTES);
        let end = end.split_once('\n').map_or("", |(_, whole)| whole);
        Some(match stream {
            Some(tool) => Self::Stream(Stream::of(tool, end.lines(), true)),
            None => Self::Text(end.to_string()),
        })
    }
}

/// The start of what the file at `path` holds: all of it, unless it's huge.
#[must_use]
pub fn text_start(path: &Path) -> String {
    let mut bytes = Vec::new();
    if let Ok(file) = File::open(path) {
        let _ = file.take(TEXT_BYTES).read_to_end(&mut bytes);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The tool's own name for the talk that the file at `path` is of, which a stream's first
/// line says. None when the file is no stream.
#[must_use]
pub fn conversation(path: &Path) -> Option<String> {
    let mut first = String::new();
    BufReader::new(File::open(path).ok()?.take(START_BYTES))
        .read_line(&mut first)
        .ok()?;
    let event = serde_json::from_str::<Value>(&first).ok()?;
    let name = match starts_stream(&first)? {
        Tool::Claude => &event["session_id"],
        Tool::Codex => &event["thread_id"],
        Tool::Agy => &event["conversation_id"],
        Tool::Opencode => &event["sessionID"],
    };
    name.as_str()
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

/// The next `bytes` of the file, as text.
pub(crate) fn text(file: &mut File, bytes: u64) -> String {
    let mut read = Vec::new();
    let _ = file.take(bytes).read_to_end(&mut read);
    String::from_utf8_lossy(&read).into_owned()
}

/// The tool whose stream this line starts, if it starts one. Each tool's first line is of
/// its own kind.
pub(crate) fn starts_stream(line: &str) -> Option<Tool> {
    let event = serde_json::from_str::<Value>(line).ok()?;
    let starts = |tool: &Tool| match tool {
        Tool::Claude => event["type"] == "system" && event["subtype"] == "init",
        Tool::Codex => event["type"] == "thread.started",
        Tool::Agy => event["event"] == "init",
        // It has no line that only starts it: each line names the talk.
        Tool::Opencode => event["sessionID"].is_string() && event["type"].is_string(),
    };
    Tool::ALL.into_iter().find(starts)
}

/// Reads a stream a line at a time, as the lines come.
#[derive(Debug)]
pub struct Reader {
    tool: Tool,
    stream: Stream,
    /// The step that the agent is writing, whose text comes in parts.
    writing: Option<usize>,
    /// The blank start of a text that has no word yet. A step starts with its first word.
    blank: String,
    /// What a line told of before, by the tool's name for it. A tool says when a thing
    /// starts and when it ends, and it's one step.
    told: HashSet<String>,
    /// agy's count of the step that it's writing.
    part: Option<i64>,
}

impl Reader {
    /// A reader of the end of a stream of `tool`'s: `cut` says that lines before it were
    /// left out.
    #[must_use]
    pub fn new(tool: Tool, cut: bool) -> Self {
        Self {
            tool,
            stream: Stream {
                earlier: cut,
                ..Stream::default()
            },
            writing: None,
            blank: String::new(),
            told: HashSet::new(),
            part: None,
        }
    }

    /// What the lines so far say.
    #[must_use]
    pub fn stream(&self) -> &Stream {
        &self.stream
    }

    /// Which of the stream's steps the agent is writing now, if it's writing one.
    #[must_use]
    pub fn writing(&self) -> Option<usize> {
        self.writing
    }

    /// Take what one line says, after the stream's first one. A line that isn't JSON says
    /// nothing: the last one may be only half there, while the agent prints it.
    pub fn take(&mut self, line: &str) {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            return;
        };
        match self.tool {
            Tool::Claude => self.claude(&event),
            Tool::Codex => self.codex(&event),
            Tool::Agy => self.agy(&event),
            Tool::Opencode => self.opencode(&event),
        }
    }

    /// One line of Claude Code's stream.
    fn claude(&mut self, event: &Value) {
        // An agent that this one started has a parent. Its steps aren't this one's.
        let own = event["parent_tool_use_id"].is_null();
        match event["type"].as_str() {
            Some("stream_event") if own => self.part(&event["event"]),
            Some("assistant") if own => {
                let parts = event["message"]["content"].as_array();
                for part in parts.into_iter().flatten() {
                    self.whole(part);
                }
            }
            Some("result") => {
                let answer = event["result"].as_str().filter(|text| !text.is_empty());
                self.stream.result = answer.map(str::to_string);
            }
            _ => {}
        }
    }

    /// One line of codex's stream. An item is a thing that the agent says or does, and the
    /// stream names it when it starts and when it's done.
    fn codex(&mut self, event: &Value) {
        let item = &event["item"];
        match event["type"].as_str() {
            Some("item.started" | "item.updated" | "item.completed") => {}
            Some("turn.failed") => return self.say(&event["error"]["message"]),
            Some("error") => return self.say(&event["message"]),
            _ => return,
        }
        let step = match item["type"].as_str() {
            // What it says comes whole, when it's done.
            Some("agent_message") if event["type"] == "item.completed" => {
                let text = item["text"].as_str().filter(|text| !text.trim().is_empty());
                self.stream.result = text.map(str::to_string).or(self.stream.result.take());
                text.map(|text| Step::Said(text.to_string()))
            }
            Some("command_execution") => Some(used("shell", &item["command"])),
            Some("file_change") => {
                let paths = item["changes"].as_array().into_iter().flatten();
                let paths: Vec<&str> = paths.filter_map(|change| change["path"].as_str()).collect();
                Some(used("edit", &Value::String(paths.join(" "))))
            }
            Some("mcp_tool_call") => {
                let names = [&item["server"], &item["tool"]].map(|name| name.as_str());
                let name: Vec<&str> = names.into_iter().flatten().collect();
                Some(used(&name.join("."), &item["arguments"]))
            }
            Some("web_search") => Some(used("web_search", &item["query"])),
            Some("error") => return self.say(&item["message"]),
            // The rest says nothing to show: what it thought, and a tool call that another
            // item tells of.
            _ => None,
        };
        // An item that starts with nothing to show yet is still to tell when it ends.
        let Some(step) = step else { return };
        let new = item["id"]
            .as_str()
            .is_none_or(|id| self.told.insert(id.to_string()));
        if new {
            self.stream.steps.push(step);
        }
    }

    /// One line of agy's stream. A step is a thing that the agent says or does, by its
    /// count. What it says comes in parts.
    fn agy(&mut self, event: &Value) {
        if event["event"] == "result" {
            let answer = event["result"]["response"].as_str().map(str::trim_end);
            self.stream.result = answer.filter(|text| !text.is_empty()).map(str::to_string);
            return;
        }
        let update = &event["step_update"];
        let count = update["step_index"].as_i64();
        match update["step_type"].as_str() {
            Some("agent_response") => {
                if self.part != count {
                    self.part = count;
                    self.writing = None;
                    self.blank.clear();
                }
                self.write(update["text_delta"].as_str().unwrap_or_default());
                if update["state"] == "DONE" {
                    self.writing = None;
                }
            }
            Some("tool") => {
                let new = count.is_none_or(|count| self.told.insert(count.to_string()));
                if new {
                    let name = update["tool_name"].as_str().unwrap_or("tool");
                    let step = used(name, &update["tool_info"]["parameters"]);
                    self.stream.steps.push(step);
                }
            }
            _ => {}
        }
    }

    /// One line of opencode's stream. What it says comes whole.
    fn opencode(&mut self, event: &Value) {
        let part = &event["part"];
        match event["type"].as_str() {
            Some("text") => {
                let text = part["text"].as_str().filter(|text| !text.trim().is_empty());
                if let Some(text) = text {
                    self.stream.result = Some(text.to_string());
                    self.stream.steps.push(Step::Said(text.to_string()));
                }
            }
            Some("tool_use") => {
                let name = part["tool"].as_str().unwrap_or("tool");
                self.stream.steps.push(used(name, &part["state"]["input"]));
            }
            Some("error") => {
                let error = &event["error"];
                let message = [&error["data"]["message"], &error["message"], &error["name"]];
                let message = message.into_iter().find(|message| message.is_string());
                self.say(message.unwrap_or(&Value::Null));
            }
            _ => {}
        }
    }

    /// The tool says why it failed, in a step of its own.
    fn say(&mut self, message: &Value) {
        let message = message.as_str().filter(|text| !text.trim().is_empty());
        self.stream
            .steps
            .extend(message.map(|text| Step::Said(text.to_string())));
    }

    /// Take a part of a message, which comes while the agent writes the message.
    fn part(&mut self, part: &Value) {
        match part["type"].as_str() {
            // What comes now is no more of the text before.
            Some("content_block_start") => {
                self.writing = None;
                self.blank.clear();
            }
            Some("content_block_delta") if part["delta"]["type"] == "text_delta" => {
                self.write(part["delta"]["text"].as_str().unwrap_or_default());
            }
            _ => {}
        }
    }

    /// Add `text` to what the agent is writing.
    fn write(&mut self, text: &str) {
        if let Some(Step::Said(said)) = self.writing.and_then(|at| self.stream.steps.get_mut(at)) {
            said.push_str(text);
            return;
        }
        self.blank.push_str(text);
        if self.blank.trim().is_empty() {
            return;
        }
        let said = std::mem::take(&mut self.blank);
        self.writing = Some(self.stream.steps.len());
        self.stream.steps.push(Step::Said(said));
    }

    /// Take one whole part of a message. A text that came in parts first is here again, all
    /// of it: it takes the place of the step that the parts made.
    fn whole(&mut self, part: &Value) {
        let step = step(part);
        if part["type"] != "text" {
            self.stream.steps.extend(step);
            return;
        }
        self.blank.clear();
        match (self.writing.take(), step) {
            (Some(at), Some(step)) => self.stream.steps[at] = step,
            (Some(at), None) => drop(self.stream.steps.remove(at)),
            (None, step) => self.stream.steps.extend(step),
        }
    }
}

impl Step {
    /// The step as markdown: what the agent said, as it said it, or the tool that it used,
    /// in a line of a list.
    #[must_use]
    pub fn source(&self) -> String {
        match self {
            Self::Said(text) => text.clone(),
            Self::Used { tool, input } => format!("- **{tool}** {}", code(input))
                .trim_end()
                .to_string(),
        }
    }

    /// What goes between the step before this one, `before`, and this one, in markdown.
    /// The tools that follow each other are one list.
    #[must_use]
    pub fn gap(&self, before: &Self) -> &'static str {
        match (before, self) {
            (Self::Used { .. }, Self::Used { .. }) => "\n",
            _ => "\n\n",
        }
    }
}

impl Stream {
    /// The stream of `tool`'s that these lines are, after the first one. `cut` says that
    /// lines before them were left out.
    fn of<'a>(tool: Tool, lines: impl Iterator<Item = &'a str>, cut: bool) -> Self {
        let mut reader = Reader::new(tool, cut);
        for line in lines {
            reader.take(line);
        }
        let mut stream = reader.stream;
        if stream.steps.len() > STEPS {
            stream.steps.drain(..stream.steps.len() - STEPS);
            stream.earlier = true;
        }
        stream
    }

    /// The steps as markdown: what the agent said as it said it, and each tool that it used
    /// in a line of a list.
    #[must_use]
    pub fn markdown(&self) -> String {
        let mut markdown = String::new();
        if self.earlier {
            markdown.push_str(EARLIER);
        }
        let mut before = None;
        for step in &self.steps {
            let gap = before.map_or("\n\n", |before| step.gap(before));
            if !markdown.is_empty() {
                markdown.push_str(gap);
            }
            markdown.push_str(step.source().trim());
            before = Some(step);
        }
        markdown
    }

    /// The run's report: the agent's answer. For an agent that ended with none, such as one
    /// that m8r killed, the steps that it got to.
    #[must_use]
    pub fn report(&self) -> String {
        self.result.clone().unwrap_or_else(|| self.markdown())
    }
}

/// The step that one part of an agent's message is, if it's one to show. What it thought is
/// not.
fn step(part: &Value) -> Option<Step> {
    match part["type"].as_str()? {
        "text" => {
            let text = part["text"].as_str()?;
            (!text.trim().is_empty()).then(|| Step::Said(text.to_string()))
        }
        "tool_use" => Some(used(part["name"].as_str()?, &part["input"])),
        _ => None,
    }
}

/// The step for a tool that the agent used, by the tool's name, with its input.
fn used(tool: &str, input: &Value) -> Step {
    Step::Used {
        // A name is letters, digits and a few marks. Anything else could be markdown.
        tool: tool
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || "_-.:".contains(*c))
            .collect(),
        input: one_line(input),
    }
}

/// A tool's input in one line: each value with its name, and as much of that as fits.
fn one_line(input: &Value) -> String {
    let words = |value: &Value| match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    let text = match input {
        Value::Object(fields) => {
            let fields = fields
                .iter()
                .map(|(name, value)| format!("{name}: {}", words(value)));
            fields.collect::<Vec<_>>().join(", ")
        }
        other => words(other),
    };
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= INPUT_CHARS {
        return line;
    }
    let start: String = line.chars().take(INPUT_CHARS).collect();
    format!("{start}…")
}

/// `text` as code in a line of markdown, whatever is in it: the marks around it are longer
/// than any run of them inside.
fn code(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let longest = text
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let marks = "`".repeat(longest + 1);
    format!("{marks} {text} {marks}")
}
