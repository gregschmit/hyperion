{
  // A terminal's page. xterm.js shows what the terminal prints and takes what you type, and
  // a WebSocket carries both (see `api::terminals::socket` for what goes over it).
  const box = document.getElementById('terminal');
  const status = document.getElementById('terminal-status');
  const keys = document.querySelector('.terminal-keys');
  const say = (text) => { status.textContent = text; };

  // The stylesheet says how the terminal looks.
  const style = getComputedStyle(box);
  const term = new Terminal({
    cursorBlink: true,
    fontFamily: style.fontFamily,
    fontSize: parseFloat(style.fontSize),
    scrollback: 10000,
    theme: { background: style.backgroundColor, foreground: style.color },
  });
  const fit = new FitAddon.FitAddon();
  term.loadAddon(fit);
  term.open(box.firstElementChild);
  fit.fit();
  term.focus();
  // An address that a command prints is a link, which opens in another tab: a tool's login
  // gives one to sign in at. A long address goes over more than one row, so the link is
  // found in all the rows of its line.
  term.registerLinkProvider({
    provideLinks(row, found) {
      const buffer = term.buffer.active;
      let first = row - 1;
      while (first > 0 && buffer.getLine(first)?.isWrapped) first -= 1;
      let last = row - 1;
      while (buffer.getLine(last + 1)?.isWrapped) last += 1;
      let text = '';
      for (let at = first; at <= last; at += 1) text += buffer.getLine(at)?.translateToString(false) ?? '';
      const place = (at) => ({ x: (at % term.cols) + 1, y: first + Math.floor(at / term.cols) + 1 });
      const links = [];
      for (const match of text.matchAll(/https?:\/\/[^\s"'<>`]+/g)) {
        // A sentence's own mark after an address is no part of it.
        const address = match[0].replace(/[.,;:!?)\]}]+$/, '');
        links.push({
          range: { start: place(match.index), end: place(match.index + address.length - 1) },
          text: address,
          activate: () => window.open(address, '_blank', 'noopener'),
        });
      }
      found(links.length > 0 ? links : undefined);
    },
  });
  // The terminal is as big as its box, whatever changes that: the window, or a phone's
  // keyboard.
  new ResizeObserver(() => fit.fit()).observe(box);

  // The most that one message carries of what you typed, in bytes. m8r takes no message of
  // more than four times this, and a paste can be any size.
  const PART = 16 * 1024;
  const encoder = new TextEncoder();
  // The page's connection to the terminal, when it has one or waits for one.
  let socket = null;
  // The terminal has ended, or the page has no way back to it.
  let over = false;
  // How long to wait before the page looks for the terminal again, in milliseconds.
  let wait = 1000;

  const open = () => socket?.readyState === WebSocket.OPEN;
  // A page is this small only for a moment, as while the browser lays it out. A program
  // that draws for such a size erases its lines on every page, so m8r takes none.
  const LEAST = { rows: 2, cols: 10 };
  const sendSize = () => {
    if (term.rows < LEAST.rows || term.cols < LEAST.cols) return;
    if (open()) socket.send(JSON.stringify({ rows: term.rows, cols: term.cols }));
  };
  // What you typed while the page had no connection, in its order. It goes when the page has
  // one. So a line that you type across that moment arrives whole, and not its end alone.
  let waiting = [];
  const send = (bytes) => {
    if (!open()) {
      waiting.push(bytes);
      return;
    }
    for (let at = 0; at < bytes.length; at += PART) socket.send(bytes.subarray(at, at + PART));
  };

  // A program can ask the terminal something, such as where the cursor is. xterm.js answers
  // by itself, and gives the answer as it gives what you type. Each page that shows the
  // terminal draws the question, and a page that comes back draws it again. So the page
  // tells an answer from what you type, and says which question it's for. m8r takes the
  // first answer to a question (see `Terminal::answer`).
  //
  // A question is a control sequence, which starts with an ESC. So xterm.js gets what the
  // terminal printed in pieces that each start at an ESC, and a question's place is where
  // the ESC of its piece is in all that the terminal printed. That's the same on each page,
  // however m8r's messages cut what the terminal printed.
  const ESC = 0x1b;
  // How many bytes the terminal had printed, up to the last that m8r sent to this page.
  let printed = 0;
  // Where the last ESC in those is. With none yet: where this page's part of them starts.
  let escape = 0;
  // For each piece that xterm.js still has to draw, the oldest first: the place of a
  // question in it. Null for what isn't the terminal's.
  const places = [];
  // The place of the question that xterm.js answers now.
  let asked = null;
  // How many bytes xterm.js still has to draw. A page that nobody looks at draws slowly,
  // and xterm.js takes no more once 50 MB wait. Well before that, at twice what m8r keeps of
  // a terminal, the page lets go of the terminal and draws what it has. Then it asks for the
  // terminal again, and m8r sends what it keeps.
  const BEHIND = 2 * 1024 * 1024;
  let pending = 0;
  let behind = false;
  const letGo = () => {
    if (behind) return;
    behind = true;
    const mine = socket;
    socket = null;
    mine?.close();
    say('This page fell behind the terminal, and catches up.');
    if (pending === 0) caughtUp();
  };
  const caughtUp = () => {
    behind = false;
    again();
  };
  // xterm.js draws what it gets in its own time, each piece whole and in its turn.
  const draw = (data, place = null) => {
    places.push(place);
    pending += data.length;
    try {
      term.write(data, () => {
        places.shift();
        asked = null;
        pending -= data.length;
        if (behind && pending === 0) caughtUp();
      });
    } catch {
      // xterm.js took none of it, so it no longer shows the terminal as it is.
      places.pop();
      pending -= data.length;
      letGo();
    }
  };
  // xterm.js comes here first for each of these, and then answers.
  const question = () => {
    asked = places[0];
    return false;
  };
  // All that xterm.js 6.0.0 answers by itself: what the terminal is (two ways), its status
  // and where the cursor is (two ways), a mode (two ways), the window, the focus when a
  // program turns its reports on, a setting, and a color. Check the list with a new xterm.js:
  // it's every `triggerDataEvent` there that doesn't say that someone typed, but for the two
  // that report that the focus came or went. Those are no answers: they come when someone
  // goes to the page or leaves it, and they go as what someone types.
  const questions = [
    { final: 'c' }, { prefix: '>', final: 'c' }, { final: 'n' }, { prefix: '?', final: 'n' },
    { intermediates: '$', final: 'p' }, { prefix: '?', intermediates: '$', final: 'p' },
    { final: 't' }, { prefix: '?', final: 'h' },
  ];
  for (const id of questions) term.parser.registerCsiHandler(id, question);
  term.parser.registerDcsHandler({ intermediates: '$', final: 'q' }, question);
  for (const color of [4, 10, 11, 12]) term.parser.registerOscHandler(color, question);

  // Nothing is typed here any more: the terminal takes no keys, and no cursor shows where.
  const finish = (text) => {
    over = true;
    term.options.disableStdin = true;
    waiting = [];
    draw('\x1b[?25l');
    say(text);
  };

  const connect = () => {
    const address = new URL(box.dataset.socket, location.href);
    address.protocol = address.protocol === 'https:' ? 'wss:' : 'ws:';
    // What a connection says counts while it's the page's own.
    const mine = new WebSocket(address);
    socket = mine;
    mine.binaryType = 'arraybuffer';
    mine.addEventListener('open', () => {
      if (socket !== mine) return;
      wait = 1000;
      say('');
      sendSize();
      const typed = waiting;
      waiting = [];
      for (const bytes of typed) send(bytes);
    });
    mine.addEventListener('message', ({ data }) => {
      if (socket !== mine) return;
      if (typeof data !== 'string') {
        if (pending > BEHIND) {
          letGo();
          return;
        }
        const bytes = new Uint8Array(data);
        let start = 0;
        for (let at = 1; at <= bytes.length && socket === mine; at += 1) {
          if (at < bytes.length && bytes[at] !== ESC) continue;
          if (bytes[start] === ESC) escape = printed + start;
          draw(bytes.subarray(start, at), escape);
          start = at;
        }
        printed += bytes.length;
        return;
      }
      const { event, at, exit_status } = JSON.parse(data);
      // What follows is the terminal from the start of what m8r keeps of it. The reset goes
      // in with what the terminal prints, after all that isn't drawn yet.
      if (event === 'start') {
        printed = at;
        escape = at;
        draw('\x1bc');
      }
      if (event === 'ended') {
        finish(`ended: ${exit_status === null ? 'a signal killed it' : `exit status ${exit_status}`}`);
      }
    });
    mine.addEventListener('close', () => {
      if (socket === mine) lost();
    });
  };

  // Connect again, later each time that it comes to this with no connection between.
  const again = () => {
    setTimeout(connect, wait);
    wait = Math.min(wait * 2, 15000);
  };

  // The connection is gone, and the terminal didn't end. Ask for the page again, which says
  // whether the terminal is still there and whether m8r still knows you. If both, or if m8r
  // gives no answer, connect again: m8r then sends what the page missed.
  const lost = async () => {
    socket = null;
    if (over) return;
    say('This page lost the terminal, and looks for it again.');
    const answer = await fetch(location.href, { method: 'HEAD', cache: 'no-store' }).catch(() => null);
    if (answer?.status === 404) {
      finish('This terminal is gone: someone closed it, or m8r started again.');
      return;
    }
    if (answer?.status === 401 || answer?.status === 403) {
      finish('Your session ended. Load the page again.');
      return;
    }
    again();
  };

  // "Ctrl" of the keys below: it makes the next character that you type a control character,
  // as the key does on a keyboard.
  let ctrl = false;
  const hold = (held) => {
    ctrl = held;
    keys.querySelector('[data-key="ctrl"]').setAttribute('aria-pressed', held);
  };
  term.onData((data) => {
    if (asked !== null) {
      if (open()) socket.send(JSON.stringify({ answer: data, at: asked }));
      return;
    }
    if (ctrl) {
      hold(false);
      const code = data.length === 1 ? data.toUpperCase().charCodeAt(0) : 0;
      // "@" to "_", with the letters between them: Ctrl takes 64 off each.
      if (code >= 64 && code <= 95) data = String.fromCharCode(code - 64);
    }
    send(encoder.encode(data));
  });
  // A mouse report of the old kind: each character is one byte.
  term.onBinary((data) => send(Uint8Array.from(data, (character) => character.charCodeAt(0))));
  term.onResize(sendSize);

  // The keys that a phone's keyboard lacks. A program can ask for arrow keys of another
  // kind, as an editor does.
  const arrow = (letter) => `\x1b${term.modes.applicationCursorKeysMode ? 'O' : '['}${letter}`;
  const typed = {
    escape: () => '\x1b',
    tab: () => '\t',
    up: () => arrow('A'),
    down: () => arrow('B'),
    right: () => arrow('C'),
    left: () => arrow('D'),
  };
  // The terminal keeps the focus, so a phone keeps its keyboard up.
  keys.addEventListener('pointerdown', (event) => event.preventDefault());
  keys.addEventListener('click', (event) => {
    const key = event.target.closest('button')?.dataset.key;
    if (!key) return;
    if (key === 'ctrl') hold(!ctrl);
    else term.input(typed[key]());
    term.focus();
  });

  // A phone's keyboard covers the lower part of the page, and the page's height doesn't
  // change with it. So the page takes the height that shows, and leaves its header out while
  // that's little. Not while someone has zoomed in: then less shows too.
  const shown = window.visualViewport;
  const resize = () => {
    if (Math.abs(shown.scale - 1) > 0.01) return;
    document.documentElement.style.setProperty('--shown', `${shown.height}px`);
    document.body.classList.toggle('short', shown.height < 480);
    // A browser that moved the page up for the keyboard moves it back.
    if (shown.offsetTop > 0) window.scrollTo(0, 0);
  };
  if (shown) {
    shown.addEventListener('resize', resize);
    shown.addEventListener('scroll', resize);
    resize();
  }

  connect();
}
