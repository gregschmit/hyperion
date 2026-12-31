// Voice for a session: talk in place of typing, and hear what the agent says. A page marks
// where the controls go with `.voice` (see agent_sessions/voice.html), and a session's page
// tells this script what the agent says, a step at a time (see agent_sessions/show.html).
// m8r turns a recording into text and text into speech, at /voice.
(() => {
  if (window.m8rVoice) return;
  const AudioContext = window.AudioContext || window.webkitAudioContext;
  const widgets = [...document.querySelectorAll('.voice')];
  // A browser gives a microphone only to a page that came over HTTPS, or from this computer.
  const able = Boolean(AudioContext && window.MediaRecorder && navigator.mediaDevices?.getUserMedia);
  // The choice lasts from page to page: a session starts on one page and answers on another.
  const KEY = 'm8r-voice';
  const kept = () => {
    try { return localStorage.getItem(KEY) === 'on'; } catch { return false; }
  };
  let on = able && kept();

  // How loud counts as speech, of 1, and how long a pause ends what you say.
  const SPEECH = 0.02;
  const PAUSE = 1600;
  // With no word in this long, the recording ends with nothing to send.
  const NOTHING = 10000;
  const LONGEST = 120000;
  // What the speech model gets at a time, in characters: a few sentences, so that the first
  // of an answer is heard soon.
  const PIECE = 400;

  const part = (widget, name) => widget.querySelector(`[data-voice="${name}"]`);
  const say = (text) => {
    for (const widget of widgets) part(widget, 'says').textContent = text;
  };

  // One context for all the sound of the page, made at the first use. `heard` measures the
  // microphone and plays nothing. `spoken` measures the voice on its way out.
  let context = null;
  let heard = null;
  let spoken = null;
  const audio = () => {
    if (!context) {
      context = new AudioContext();
      heard = context.createAnalyser();
      spoken = context.createAnalyser();
      for (const analyser of [heard, spoken]) {
        analyser.fftSize = 512;
        analyser.smoothingTimeConstant = 0.75;
      }
      spoken.connect(context.destination);
    }
    return context;
  };
  // A browser plays no sound for a page that nobody has touched yet.
  const awake = async () => {
    const context = audio();
    if (context.state === 'running') return true;
    const wait = new Promise((resolve) => setTimeout(resolve, 800));
    await Promise.race([context.resume().catch(() => {}), wait]);
    return context.state === 'running';
  };
  // The answer waits for that touch, or for voice to go off.
  let wake = null;
  const woken = () => new Promise((resolve) => { wake = resolve; });

  // The meter: bars for what the microphone hears, or for what the voice says. The voice is
  // a mix of green and pink, and so are the bars. Low sound is in the middle and high sound
  // at both ends, so that speech moves both colors.
  let measured = null;
  let frame = 0;
  const levels = new Uint8Array(256);
  const wave = new Uint8Array(512);
  // Where each band of sound starts, of the analyser's 256: narrow bands low, where speech
  // is, and wide ones high. The last one ends near 6 kHz.
  const starts = [1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 15, 19, 24, 30, 38, 49, 64];
  const BANDS = starts.length - 1;
  const draw = () => {
    frame = requestAnimationFrame(draw);
    if (!measured) return;
    measured.getByteFrequencyData(levels);
    for (const widget of widgets) {
      const canvas = part(widget, 'meter');
      const scale = window.devicePixelRatio || 1;
      const width = Math.round(canvas.clientWidth * scale);
      const height = Math.round(canvas.clientHeight * scale);
      if (!width || !height) continue;
      if (canvas.width !== width) canvas.width = width;
      if (canvas.height !== height) canvas.height = height;
      const pen = canvas.getContext('2d');
      pen.clearRect(0, 0, width, height);
      const colors = pen.createLinearGradient(0, 0, width, 0);
      colors.addColorStop(0, '#35c27c');
      colors.addColorStop(1, '#ff5fa8');
      pen.fillStyle = colors;
      const each = width / (2 * BANDS);
      const thick = Math.max(scale, each - 2 * scale);
      for (let band = 0; band < BANDS; band += 1) {
        let loud = 0;
        for (let at = starts[band]; at < starts[band + 1]; at += 1) loud = Math.max(loud, levels[at]);
        const tall = Math.max(scale, (loud / 255) * height);
        for (const bar of [BANDS - 1 - band, BANDS + band]) {
          pen.fillRect(bar * each + scale, (height - tall) / 2, thick, tall);
        }
      }
    }
  };
  const meter = (analyser) => {
    measured = analyser;
    for (const widget of widgets) part(widget, 'meter').hidden = !analyser;
    if (analyser && !frame) frame = requestAnimationFrame(draw);
    if (!analyser && frame) {
      cancelAnimationFrame(frame);
      frame = 0;
    }
  };

  // What you say: a recording, which ends when you stop it or stay quiet.
  let recording = null;
  const talks = (label) => {
    for (const widget of widgets) part(widget, 'talk').textContent = label;
  };
  const end = (send) => {
    if (!recording) return;
    const { stream, recorder, source, spoke, clock } = recording;
    recording.send = send && spoke;
    recording = null;
    clearInterval(clock);
    source.disconnect();
    if (recorder.state !== 'inactive') recorder.stop();
    for (const track of stream.getTracks()) track.stop();
    talks('Talk');
    meter(null);
    if (!send) say('');
    else if (!spoke) say('m8r heard nothing.');
  };
  // How loud the microphone is, ten times a second. A clock asks, and not the meter, which
  // stands still while the page is behind another one.
  function listening() {
    if (!recording) return;
    heard.getByteTimeDomainData(wave);
    let sum = 0;
    for (const sample of wave) sum += ((sample - 128) / 128) ** 2;
    const loud = Math.sqrt(sum / wave.length);
    const now = performance.now();
    if (loud > SPEECH) {
      recording.spoke = true;
      recording.quiet = 0;
    } else if (recording.spoke) {
      recording.quiet ||= now;
      if (now - recording.quiet > PAUSE) end(true);
      return;
    }
    const long = now - recording.started;
    if (long > LONGEST || (!recording.spoke && long > NOTHING)) end(true);
  }
  const listen = async (form) => {
    hush();
    let stream;
    try {
      stream = await navigator.mediaDevices.getUserMedia({
        audio: { echoCancellation: true, noiseSuppression: true },
      });
    } catch {
      say('The browser gave m8r no microphone.');
      return;
    }
    await awake();
    const source = audio().createMediaStreamSource(stream);
    source.connect(heard);
    const recorder = new MediaRecorder(stream);
    const state = { stream, recorder, source, started: performance.now(), spoke: false, quiet: 0 };
    const chunks = [];
    recorder.addEventListener('dataavailable', (event) => {
      if (event.data.size) chunks.push(event.data);
    });
    recorder.addEventListener('stop', () => {
      if (state.send) written(form, new Blob(chunks, { type: recorder.mimeType }));
    });
    recorder.start();
    state.clock = setInterval(listening, 100);
    recording = state;
    talks('Done');
    say('Listening. Stay quiet for a moment, or select Done, and m8r sends it.');
    meter(heard);
  };

  // A recording as a WAV file, 16 kHz and one channel: what every speech model reads.
  const wav = async (blob) => {
    const RATE = 16000;
    const sound = await audio().decodeAudioData(await blob.arrayBuffer());
    const Offline = window.OfflineAudioContext || window.webkitOfflineAudioContext;
    const offline = new Offline(1, Math.max(1, Math.ceil(sound.duration * RATE)), RATE);
    const source = offline.createBufferSource();
    source.buffer = sound;
    source.connect(offline.destination);
    source.start();
    const samples = (await offline.startRendering()).getChannelData(0);
    const file = new DataView(new ArrayBuffer(44 + samples.length * 2));
    const text = (at, letters) => {
      for (let i = 0; i < letters.length; i += 1) file.setUint8(at + i, letters.charCodeAt(i));
    };
    text(0, 'RIFF');
    file.setUint32(4, 36 + samples.length * 2, true);
    text(8, 'WAVEfmt ');
    file.setUint32(16, 16, true);
    file.setUint16(20, 1, true);
    file.setUint16(22, 1, true);
    file.setUint32(24, RATE, true);
    file.setUint32(28, RATE * 2, true);
    file.setUint16(32, 2, true);
    file.setUint16(34, 16, true);
    text(36, 'data');
    file.setUint32(40, samples.length * 2, true);
    for (let i = 0; i < samples.length; i += 1) {
      const sample = Math.max(-1, Math.min(1, samples[i]));
      file.setInt16(44 + i * 2, sample < 0 ? sample * 0x8000 : sample * 0x7fff, true);
    }
    return file.buffer;
  };

  // m8r's answer to a request, or its reason as an error.
  const asked = async (path, type, body) => {
    const answer = await fetch(path, { method: 'POST', headers: { 'Content-Type': type }, body });
    if (answer.ok) return answer;
    const why = await answer.json().catch(() => ({}));
    throw new Error(why.error || `m8r answered ${answer.status}.`);
  };

  // What you said goes into the box as text, and the box sends it, as Enter does.
  const written = async (form, blob) => {
    say('m8r writes what you said.');
    try {
      const answer = await asked('/voice/transcriptions', 'audio/wav', await wav(blob));
      const text = ((await answer.json()).text || '').trim();
      if (!text) {
        say('m8r heard no words.');
        return;
      }
      const box = form.querySelector('textarea[name="prompt"]');
      const typed = box.value.trim();
      box.value = typed ? `${typed} ${text}` : text;
      box.dispatchEvent(new Event('input', { bubbles: true }));
      say('');
      form.requestSubmit();
    } catch (problem) {
      say(problem.message);
    }
  };

  // What the agent says, as speech: one piece plays while m8r makes the next.
  let pieces = [];
  let playing = null;
  let speaking = false;
  let waiting = [];
  const sound = async (text) => {
    const answer = await asked('/voice/speech', 'application/json', JSON.stringify({ text }));
    return audio().decodeAudioData(await answer.arrayBuffer());
  };
  // A piece's sound, asked for once. A failure counts when the piece's turn comes.
  const made = (piece) => {
    if (!piece.sound) {
      piece.sound = sound(piece.text);
      piece.sound.catch(() => {});
    }
    return piece.sound;
  };
  const play = (buffer) => new Promise((resolve) => {
    const source = audio().createBufferSource();
    source.buffer = buffer;
    source.connect(spoken);
    playing = source;
    source.addEventListener('ended', () => {
      playing = null;
      resolve();
    });
    source.start();
  });
  const speak = async () => {
    if (speaking) return;
    speaking = true;
    let problem = '';
    while (pieces.length && on) {
      const piece = pieces.shift();
      if (pieces[0]) made(pieces[0]);
      try {
        const buffer = await made(piece);
        while (on && !(await awake())) {
          say('Click the page to hear the answer.');
          await woken();
        }
        if (!on) break;
        meter(spoken);
        say('');
        await play(buffer);
      } catch (why) {
        problem = why.message;
        break;
      }
    }
    pieces = [];
    speaking = false;
    if (!recording) meter(null);
    say(problem);
    for (const done of waiting.splice(0)) done();
  };
  function hush() {
    pieces = [];
    if (playing) {
      try { playing.stop(); } catch { /* It has ended. */ }
    }
  }

  // The words of a step, with no code, table or folded part: those are to read.
  const words = (html) => {
    const step = document.createElement('div');
    step.innerHTML = html;
    for (const skipped of step.querySelectorAll('pre, table, details, img, svg')) skipped.remove();
    for (const block of step.querySelectorAll('p, li, h1, h2, h3, h4, h5, h6, br, blockquote')) {
      block.append('\n');
    }
    return step.textContent.replace(/[ \t]+/g, ' ').replace(/\s*\n\s*/g, '\n').trim();
  };
  const queue = (text) => {
    let piece = '';
    const add = () => {
      // One sentence that goes on and on still gets to the model in parts.
      for (let at = 0; at < piece.length; at += 3 * PIECE) {
        pieces.push({ text: piece.slice(at, at + 3 * PIECE), sound: null });
      }
      piece = '';
    };
    for (const sentence of text.split(/(?<=[.!?:])\s+|\n+/)) {
      if (!sentence.trim()) continue;
      if (piece && piece.length + sentence.length > PIECE) add();
      piece = piece ? `${piece} ${sentence}` : sentence;
    }
    if (piece) add();
    if (pieces.length) speak();
  };

  // A session's page says each step of the agent here. m8r says a step when the agent has
  // written all of it, and only what's new of a step that it said before.
  const open = new Map();
  const told = new Map();
  const tell = (id, html) => {
    const text = words(html);
    const before = told.get(id) || '';
    told.set(id, text);
    queue(text.startsWith(before) ? text.slice(before.length) : text);
  };
  window.m8rVoice = {
    tell(id, html, writing) {
      if (!on) return;
      if (writing) {
        open.set(id, html);
        return;
      }
      open.delete(id);
      tell(id, html);
    },
    // The turn is over. The page waits for this before it loads again, which would cut the
    // voice off.
    over() {
      if (on) for (const [id, html] of open) tell(id, html);
      open.clear();
      if (!speaking && !pieces.length) return Promise.resolve();
      return new Promise((resolve) => waiting.push(resolve));
    },
  };

  const set = (value) => {
    on = value;
    try { localStorage.setItem(KEY, on ? 'on' : 'off'); } catch { /* It lasts for this page. */ }
    for (const widget of widgets) {
      part(widget, 'on').checked = on;
      // Only a box for a prompt has something to send.
      part(widget, 'talk').hidden = !on || !widget.closest('form');
    }
    if (!on) {
      end(false);
      hush();
      meter(null);
      say('');
      wake?.();
    }
  };

  if (!able) return;
  for (const widget of widgets) {
    widget.hidden = false;
    part(widget, 'on').addEventListener('change', (event) => set(event.target.checked));
    part(widget, 'talk').addEventListener('click', () => {
      if (recording) end(true);
      else listen(widget.closest('form'));
    });
  }
  // A touch of the page is what lets the browser play: take the first one.
  const touched = () => {
    if (on && context) context.resume().then(() => wake?.(), () => {});
  };
  document.addEventListener('pointerdown', touched);
  document.addEventListener('keydown', touched);
  set(on);
})();
