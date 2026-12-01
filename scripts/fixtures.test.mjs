// Proves each rule of scripts/fixtures.mjs: the reading list, the expected file, the
// fixture README, the audio ban and the audio command. No sound card and no system voice:
// the voice lookup and the speech tool are fakes.
// Run: node --test scripts/fixtures.test.mjs
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { after, describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import {
  expectedTsv,
  gitTrackedFiles,
  macSpeech,
  main,
  parseReadingList,
  speechRuns,
} from "./fixtures.mjs";

const REPO = join(dirname(fileURLToPath(import.meta.url)), "..");
const READING_LIST = readFileSync(join(REPO, "docs/m0/reading-list.md"), "utf8");
const made = [];

// A git hook sets variables that would point the git calls below at the real repository.
for (const name of Object.keys(process.env)) if (name.startsWith("GIT_")) delete process.env[name];

after(() => {
  for (const folder of made) rmSync(folder, { recursive: true, force: true });
});

function scratch() {
  // The resolved path: the command writes through it, and the temporary folder is a link.
  const folder = realpathSync(mkdtempSync(join(tmpdir(), "fixtures-")));
  made.push(folder);
  return folder;
}

/** The reading list with the row of `id` replaced by `change(row)`. */
function listWith(id, change) {
  const row = new RegExp(`^\\| ${id} \\|.*$`, "m");
  assert.match(READING_LIST, row, `the reading list has a row ${id}`);
  return READING_LIST.replace(row, change);
}

const rowsOf = (text) => expectedTsv(speechRuns(parseReadingList(text))).trimEnd().split("\n");
const columnsOf = (rows, runId) => rows.find((row) => row.startsWith(`${runId}\t`)).split("\t");

describe("reading list", () => {
  it("holds 30 Vietnamese sentences, 10 English sentences, 20 terms and 40 clips", () => {
    const list = parseReadingList(READING_LIST);
    assert.deepEqual(
      [list.vi.length, list.en.length, list.terms.length, list.clips.length],
      [30, 10, 20, 40],
    );
  });

  const invalid = [
    ["a missing cell", listWith("en_001", () => "| en_001 |"), /en_001.*cells/],
    ["an extra cell", listWith("en_001", (row) => `${row} extra |`), /en_001.*cells/],
    ["an empty cell", listWith("en_001", () => "| en_001 |  |"), /en_001.*empty/],
    ["a tab in a text", listWith("en_001", () => "| en_001 | a\tb |"), /en_001.*tab/],
    ["a short ID", listWith("en_001", (row) => row.replace("en_001", "en_01")), /en_01.*ID/],
    ["a bad sentence kind", listWith("vi_001", (row) => row.replace("technical", "other")), /vi_001.*other/],
    ["a bad term policy", listWith("term_01", (row) => row.replace("keep", "drop")), /term_01.*drop/],
    ["a bad clip language", listWith("clip_001", (row) => row.replace("| vi |", "| fr |")), /clip_001.*fr/],
    ["a bad clip kind", listWith("clip_001", (row) => row.replace("plain", "mixed")), /clip_001.*mixed/],
    ["a duplicate ID", listWith("en_002", (row) => row.replace("en_002", "en_001")), /en_001.*twice/],
    ["a missing row", listWith("en_010", () => ""), /English sentences: 9, expected 10/],
    ["a wrong kind split", listWith("vi_001", (row) => row.replace("technical", "mixed")), /technical.*19, expected 20/],
    ["a wrong language split", listWith("clip_001", (row) => row.replace("| vi |", "| en |")), /Vietnamese clips: 19, expected 20/],
  ];
  for (const [name, text, reason] of invalid) {
    it(`refuses ${name} with a one-line reason`, () => {
      assert.throws(
        () => parseReadingList(text),
        (error) => reason.test(error.message) && !error.message.includes("\n"),
      );
    });
  }
});

describe("expected results", () => {
  const rows = rowsOf(READING_LIST);

  it("has the header and 100 runs, 90 with audio and 10 without", () => {
    assert.equal(rows[0], "run_id\ttext_id\tlanguage\taccent_group\tkind\texpected_terms\taudio");
    const runs = rows.slice(1).map((row) => row.split("\t"));
    assert.equal(runs.length, 100);
    assert.equal(runs.filter((run) => run[6] === "yes").length, 90);
    assert.deepEqual(
      runs.filter((run) => run[6] === "no").map((run) => run[3]),
      Array(10).fill("vn"),
    );
  });

  it("orders the runs by table and then by ID", () => {
    const ids = rows.slice(1).map((row) => row.split("\t")[0]);
    assert.deepEqual(
      [ids[0], ids[29], ids[30], ids[40], ids[50], ids[59], ids[60], ids[79], ids[80], ids[99]],
      ["vi_001", "vi_030", "en_us_001", "en_in_001", "en_vn_001", "en_vn_010", "clip_001", "clip_020", "clip_021", "clip_040"],
    );
  });

  it("keeps ID order when the reading list rows are out of order", () => {
    const move = (text, from, after) => {
      const row = text.match(new RegExp(`^\\| ${from} \\|.*\n`, "m"))[0];
      const place = new RegExp(`^(\\| ${after} \\|.*\n)`, "m");
      return text.replace(row, "").replace(place, `$1${row}`);
    };
    for (const [from, after] of [["en_001", "en_010"], ["vi_001", "vi_030"], ["clip_001", "clip_040"]]) {
      assert.deepEqual(rowsOf(move(READING_LIST, from, after)), rows, from);
    }
  });

  it("gives each kind of run its text ID, language, group and kind", () => {
    const pick = (runId) => columnsOf(rows, runId).slice(1, 5);
    assert.deepEqual(pick("vi_001"), ["vi_001", "vi", "none", "technical"]);
    assert.deepEqual(pick("vi_021"), ["vi_021", "vi", "none", "mixed"]);
    assert.deepEqual(pick("en_us_001"), ["en_001", "en", "us", "sentence"]);
    assert.deepEqual(pick("en_in_001"), ["en_001", "en", "in", "sentence"]);
    assert.deepEqual(pick("en_vn_001"), ["en_001", "en", "vn", "sentence"]);
    assert.deepEqual(pick("clip_001"), ["clip_001", "vi", "none", "plain"]);
    assert.deepEqual(pick("clip_040"), ["clip_040", "en", "us", "cross"]);
  });

  it("lists whole-word terms in term-table order, ignoring case", () => {
    const text = listWith("en_001", () => "| en_001 | PULL REQUEST: Deploy, deploy! |");
    assert.equal(columnsOf(rowsOf(text), "en_us_001")[5], "deploy;pull request");
  });

  it("does not count a term inside a longer word or next to a digit", () => {
    const text = listWith("en_001", () => "| en_001 | predeploy deploy2 2deploy \u0111cache cached |");
    assert.equal(columnsOf(rowsOf(text), "en_us_001")[5], "-");
  });

  it("is ASCII only and refuses a term that is not", () => {
    assert.match(expectedTsv(speechRuns(parseReadingList(READING_LIST))), /^[\x09\x0a\x20-\x7e]+$/);
    const text = listWith("term_01", () => "| term_01 | keep | d\u00e9ploy |").replace(
      /^\| en_001 \|.*$/m,
      "| en_001 | d\u00e9ploy |",
    );
    assert.throws(() => rowsOf(text), /ASCII/);
  });
});

const ROW = "text | not needed: no recorded voice | none";
const HEADER = "| File | Source | Consent | Accent group |\n|---|---|---|---|";

function write(root, path, content) {
  mkdirSync(dirname(join(root, path)), { recursive: true });
  writeFileSync(join(root, path), content);
}

const readme = (lines) => `# Fixtures\n\n${HEADER}\n${lines.join("\n")}\n`;
const GOOD_ROWS = [`| README.md | ${ROW} |`, `| speech/expected.tsv | ${ROW} |`, `| ipc/a.json | ${ROW} |`];

/** A small repository that passes the check: three fixture files, three README rows. */
function repository({ rows = GOOD_ROWS, files = {} } = {}) {
  const root = scratch();
  write(root, "docs/m0/reading-list.md", READING_LIST);
  write(root, "fixtures/README.md", readme(rows));
  write(root, "fixtures/ipc/a.json", "{}\n");
  write(root, "fixtures/speech/expected.tsv", expectedTsv(speechRuns(parseReadingList(READING_LIST))));
  for (const [path, content] of Object.entries(files)) write(root, path, content);
  return root;
}

/** Runs the command and returns its exit code with the lines it printed. */
function command(argv, deps) {
  const out = [];
  const err = [];
  const status = main(argv, { out: (line) => out.push(line), err: (line) => err.push(line), ...deps });
  return { status, out, err: err.join("\n") };
}

const check = (root, tracked = []) => command(["check"], { root, trackedFiles: () => tracked });

function refused(result, reason) {
  assert.equal(result.status, 1, `expected a refusal, got ${JSON.stringify(result)}`);
  assert.match(result.err, reason);
}

describe("check: the fixture README", () => {
  it("passes and prints two equal numbers when every file has one row", () => {
    const result = check(repository());
    assert.deepEqual([result.status, result.err], [0, ""]);
    assert.deepEqual(result.out, ["fixtures: files 3, README rows 3"]);
  });

  it("skips .DS_Store and reads a file name in backticks and a list of accent groups", () => {
    const rows = [...GOOD_ROWS.slice(0, 2), "| `ipc/a.json` | synthetic | not needed: no recorded voice | us, in, vn |"];
    const result = check(repository({ rows, files: { "fixtures/.DS_Store": "x" } }));
    assert.deepEqual([result.status, result.err], [0, ""]);
  });

  it("names a file without a row and prints two different numbers", () => {
    const result = check(repository({ files: { "fixtures/ipc/new.json": "{}" } }));
    refused(result, /ipc\/new\.json has no row/);
    assert.deepEqual(result.out, ["fixtures: files 4, README rows 3"]);
  });

  it("names a row without a file", () => {
    refused(check(repository({ rows: [...GOOD_ROWS, `| gone.json | ${ROW} |`] })), /gone\.json.*no file/);
  });

  it("prints two different numbers for a second row of one file", () => {
    const result = check(repository({ rows: [...GOOD_ROWS, GOOD_ROWS[2]] }));
    refused(result, /ipc\/a\.json has a second row/);
    assert.deepEqual(result.out, ["fixtures: files 3, README rows 4"]);
  });

  const badRows = [
    ["a source outside the set", "| ipc/a.json | recorded | not needed: no recorded voice | none |", /source "recorded"/],
    ["a consent outside the set", "| ipc/a.json | text | given | none |", /consent "given"/],
    ["an unknown accent group", "| ipc/a.json | text | not needed: no recorded voice | fr |", /accent group "fr"/],
    ["none inside a list", "| ipc/a.json | text | not needed: no recorded voice | none, us |", /accent group "none, us"/],
    ["a repeated accent group", "| ipc/a.json | text | not needed: no recorded voice | us, us |", /accent group "us, us"/],
    ["a missing cell", "| ipc/a.json | text | none |", /ipc\/a\.json.*cells/],
  ];
  for (const [name, row, reason] of badRows) {
    it(`names the file of a row with ${name}`, () => {
      const result = check(repository({ rows: [...GOOD_ROWS.slice(0, 2), row] }));
      refused(result, reason);
      assert.match(result.err, /ipc\/a\.json/);
    });
  }

  it("fails when the README has no table", () => {
    const root = repository();
    write(root, "fixtures/README.md", "# Fixtures\n");
    refused(check(root), /README\.md has no table/);
  });

  it("names a symbolic link under fixtures", () => {
    const root = repository();
    symlinkSync(join(root, "docs"), join(root, "fixtures/link"));
    refused(check(root), /fixtures\/link is a symbolic link/);
  });
});

const AUDIO = ["wav", "aiff", "aif", "caf", "mp3", "m4a", "flac", "ogg", "opus", "pcm", "raw"];

describe("check: no recorded voice", () => {
  for (const extension of AUDIO) {
    it(`refuses a tracked .${extension} file anywhere, in any letter case`, () => {
      for (const path of [`bench/a.${extension}`, `docs/A.${extension.toUpperCase()}`]) {
        refused(check(repository(), [path]), new RegExp(`${path.replace(".", "\\.")}.*audio`));
      }
    });

    it(`has git ignore a .${extension} file`, () => {
      const options = { cwd: REPO, encoding: "utf8" };
      const result = spawnSync("git", ["check-ignore", "--no-index", "-v", `sample.${extension}`], options);
      // The rule must come from this repository, not from the settings of one Mac, and it
      // must not be a negated rule: those are reported here too.
      assert.match(result.stdout, /^\.gitignore:\d+:[^!]/);
    });
  }

  it("accepts tracked files that are not audio", () => {
    assert.equal(check(repository(), ["scripts/a.mjs", "docs/wav.md", "a.wave"]).status, 0);
  });

  it("refuses an untracked audio file under fixtures, even with a row", () => {
    const rows = [...GOOD_ROWS, `| clip.WAV | ${ROW} |`];
    refused(check(repository({ rows, files: { "fixtures/clip.WAV": "text" } })), /fixtures\/clip\.WAV.*audio/);
  });

  for (const [name, content] of [
    ["a NUL byte", Buffer.from("RIFF\u0000data")],
    ["invalid UTF-8", Buffer.from([0x4f, 0xff, 0xfe])],
  ]) {
    it(`refuses a fixture with ${name}, so a renamed audio file fails`, () => {
      refused(check(repository({ files: { "fixtures/ipc/a.json": content } })), /fixtures\/ipc\/a\.json is not text/);
    });
  }

  it("lists the files that git tracks", () => {
    const root = scratch();
    execFileSync("git", ["init", "-q"], { cwd: root });
    write(root, "a b/c.wav", "x");
    write(root, "untracked.txt", "x");
    execFileSync("git", ["add", "--force", "a b/c.wav"], { cwd: root });
    assert.deepEqual(gitTrackedFiles(root), ["a b/c.wav"]);
  });
});

describe("check and expected: the expected file", () => {
  it("fails when the committed file differs by one byte", () => {
    const root = repository();
    const path = join(root, "fixtures/speech/expected.tsv");
    writeFileSync(path, `${readFileSync(path, "utf8")}\n`);
    refused(check(root), /expected\.tsv differs/);
  });

  it("fails when the committed file is missing", () => {
    const root = repository({ rows: GOOD_ROWS.filter((row) => !row.includes("expected")) });
    rmSync(join(root, "fixtures/speech/expected.tsv"));
    refused(check(root), /expected\.tsv is missing/);
  });

  it("prints the expected file", () => {
    const result = command(["expected"], { root: repository() });
    assert.equal(result.status, 0);
    assert.equal(`${result.out.join("\n")}\n`, expectedTsv(speechRuns(parseReadingList(READING_LIST))));
  });

  for (const name of ["check", "expected"]) {
    it(`makes ${name} exit 1 with one line on an invalid reading list`, () => {
      const root = repository({ files: { "docs/m0/reading-list.md": listWith("en_010", () => "") } });
      const result = command([name], { root, trackedFiles: () => [] });
      refused(result, /^fixtures: reading list: English sentences: 9, expected 10$/);
    });
  }

  it("prints the usage and exits 64 for an unknown command", () => {
    const result = command(["other"], { root: repository() });
    assert.equal(result.status, 64);
    assert.match(result.err, /usage:/);
  });
});

const VOICES = { "vi-VN": "Voice A", "en-US": "Voice B", "en-IN": "Voice C" };

/** A WAV file with an odd-sized chunk before its audio, as a speech tool may write one. */
function wav(audioBytes) {
  const chunk = (id, body) => {
    const size = Buffer.alloc(4);
    size.writeUInt32LE(body.length);
    return Buffer.concat([Buffer.from(id), size, body, Buffer.alloc(body.length % 2)]);
  };
  const chunks = Buffer.concat([chunk("FLLR", Buffer.alloc(3)), chunk("data", Buffer.alloc(audioBytes, 1))]);
  const size = Buffer.alloc(4);
  size.writeUInt32LE(chunks.length + 4);
  return Buffer.concat([Buffer.from("RIFF"), size, Buffer.from("WAVE"), chunks]);
}

/** A speech system without a sound card: it records each call and writes a small file. */
function fakeSpeech({ voices = VOICES, installed, write: writeAudio } = {}) {
  const calls = [];
  const listed = Object.entries(VOICES).map(([locale, name]) => ({ name, locale }));
  return {
    calls,
    defaultVoice: (locale) => voices[locale] ?? null,
    installedVoices: () => installed ?? listed,
    synthesize(request) {
      calls.push(request);
      (writeAudio ?? (({ file }) => writeFileSync(file, wav(8))))(request);
    },
  };
}

const audio = (out, { speech = fakeSpeech(), root = repository() } = {}) =>
  command(["audio", "--out", out], { root, speech });

const RUNS = speechRuns(parseReadingList(READING_LIST)).filter((run) => run.locale);

describe("audio", () => {
  it("writes 90 audio files and an index into a new folder", () => {
    const out = join(scratch(), "a", "b");
    const result = audio(out);
    assert.deepEqual([result.status, result.err], [0, ""]);
    assert.deepEqual(result.out, ["audio: files 90, index rows 90"]);
    assert.deepEqual(
      readdirSync(out).sort(),
      ["index.tsv", ...RUNS.map((run) => `${run.runId}.wav`)].sort(),
    );
  });

  it("speaks the text of each run with the default voice of its locale", () => {
    const out = scratch();
    const speech = fakeSpeech();
    audio(out, { speech });
    const voiceOf = { vi_001: "Voice A", en_us_001: "Voice B", en_in_001: "Voice C", clip_001: "Voice A", clip_021: "Voice B" };
    for (const [runId, voice] of Object.entries(voiceOf)) {
      const call = speech.calls.find(({ file }) => file === join(out, `${runId}.wav`));
      assert.equal(call.voice, voice, runId);
    }
    assert.deepEqual(
      speech.calls.map(({ file, text }) => [file, text]),
      RUNS.map((run) => [join(out, `${run.runId}.wav`), run.text]),
    );
    assert.equal(speech.calls.filter(({ voice }) => voice === "Voice C").length, 10);
    assert.equal(speech.calls.filter(({ voice }) => voice === "Voice A").length, 50);
  });

  it("writes one index row per audio file", () => {
    const out = scratch();
    audio(out);
    const rows = readFileSync(join(out, "index.tsv"), "utf8").trimEnd().split("\n");
    assert.equal(rows[0], "file\trun_id\tsource\tconsent\taccent_group\tlanguage\ttext\texpected_terms");
    assert.equal(rows.length, 91);
    const text = parseReadingList(READING_LIST).en[0].text;
    assert.equal(
      rows.find((row) => row.startsWith("en_in_001.wav")),
      `en_in_001.wav\ten_in_001\tsynthetic\tnot needed: no recorded voice\tin\ten\t${text}\t-`,
    );
  });

  it("writes through the resolved folder when --out is a link", () => {
    const real = scratch();
    const link = join(scratch(), "link");
    symlinkSync(real, link);
    const speech = fakeSpeech();
    assert.equal(audio(join(link, "new"), { speech }).status, 0);
    assert.equal(speech.calls[0].file, join(real, "new", "vi_001.wav"));
  });

  it("gives the same files on a second start and leaves other files", () => {
    const out = scratch();
    write(out, "notes.txt", "mine");
    audio(out);
    const first = [readdirSync(out).sort(), readFileSync(join(out, "index.tsv"), "utf8")];
    const second = audio(out);
    assert.deepEqual([second.status, second.out], [0, ["audio: files 90, index rows 90"]]);
    assert.deepEqual([readdirSync(out).sort(), readFileSync(join(out, "index.tsv"), "utf8")], first);
    assert.equal(readFileSync(join(out, "notes.txt"), "utf8"), "mine");
  });
});

/** The command refused with one line and never called the speech tool. */
function refusedBeforeSpeaking(result, speech, reason) {
  refused(result, reason);
  assert.ok(!result.err.includes("\n"), result.err);
  assert.deepEqual(speech.calls, []);
}

/** An error of the shape that Node gives for a tool that exits with a failure. */
function toolError(stderr) {
  return Object.assign(new Error(`Command failed: tool\n${stderr}\n`), { stderr: `${stderr}\n` });
}

describe("audio refusals", () => {
  for (const argv of [
    ["audio"],
    ["audio", "--out"],
    ["audio", "--out", ""],
    ["audio", "folder"],
    ["audio", "--other", "folder"],
  ]) {
    it(`needs --out: ${JSON.stringify(argv)}`, () => {
      const speech = fakeSpeech();
      refusedBeforeSpeaking(command(argv, { root: repository(), speech }), speech, /needs --out/);
    });
  }

  for (const [name, mark] of [
    ["a repository", (tree) => mkdirSync(join(tree, ".git"))],
    ["a linked working tree", (tree) => writeFileSync(join(tree, ".git"), "gitdir: x\n")],
  ]) {
    it(`refuses a folder inside ${name}, also through a symbolic link`, () => {
      const tree = scratch();
      mark(tree);
      mkdirSync(join(tree, "deep"));
      const link = join(scratch(), "link");
      symlinkSync(join(tree, "deep"), link);
      for (const out of [tree, join(tree, "deep", "new"), link, join(link, "new")]) {
        const speech = fakeSpeech();
        refusedBeforeSpeaking(audio(out, { speech }), speech, /inside a git working tree/);
      }
      assert.deepEqual(readdirSync(join(tree, "deep")), []);
    });
  }

  it("refuses an output that is a file, is under a file or is a link to nothing", () => {
    const folder = scratch();
    write(folder, "file", "x");
    symlinkSync(join(folder, "nothing"), join(folder, "dangling"));
    for (const out of ["file", "file/new", "dangling", "dangling/new"]) {
      const speech = fakeSpeech();
      refusedBeforeSpeaking(audio(join(folder, out), { speech }), speech, /cannot be created/);
    }
    assert.deepEqual(readdirSync(folder).sort(), ["dangling", "file"]);
  });

  it("refuses a folder that cannot be created", () => {
    const folder = scratch();
    chmodSync(folder, 0o500);
    try {
      const speech = fakeSpeech();
      refusedBeforeSpeaking(audio(join(folder, "new"), { speech }), speech, /cannot be created/);
    } finally {
      chmodSync(folder, 0o700);
    }
  });

  it("refuses a folder that it cannot look into", () => {
    const folder = scratch();
    chmodSync(folder, 0o000);
    try {
      const speech = fakeSpeech();
      refusedBeforeSpeaking(audio(join(folder, "new"), { speech }), speech, /cannot be checked.*EACCES/);
    } finally {
      chmodSync(folder, 0o700);
    }
  });

  for (const target of ["index.tsv", "clip_040.wav"]) {
    it(`refuses when ${target} is a symbolic link or a folder, and writes nothing`, () => {
      const elsewhere = join(scratch(), "kept");
      writeFileSync(elsewhere, "kept");
      for (const make of [(path) => symlinkSync(elsewhere, path), (path) => mkdirSync(path)]) {
        const out = scratch();
        make(join(out, target));
        const speech = fakeSpeech();
        refusedBeforeSpeaking(audio(out, { speech }), speech, new RegExp(`${target}.*link or a folder`));
        assert.deepEqual(readdirSync(out), [target]);
      }
      assert.equal(readFileSync(elsewhere, "utf8"), "kept");
    });
  }

  it("refuses an invalid reading list and writes nothing", () => {
    const out = join(scratch(), "new");
    const speech = fakeSpeech();
    const root = repository({ files: { "docs/m0/reading-list.md": listWith("en_010", () => "") } });
    refusedBeforeSpeaking(audio(out, { speech, root }), speech, /English sentences: 9, expected 10/);
    assert.ok(!existsSync(out));
  });

  const unusable = [
    ["no default voice", { voices: { ...VOICES, "en-IN": null } }],
    ["a default voice that is not installed", { voices: { ...VOICES, "en-IN": "Voice Z" } }],
    ["a default voice of another locale", { voices: { ...VOICES, "en-IN": "Voice B" } }],
  ];
  for (const [name, options] of unusable) {
    it(`names the locale with ${name} and writes nothing`, () => {
      const out = join(scratch(), "new");
      const speech = fakeSpeech(options);
      refusedBeforeSpeaking(audio(out, { speech }), speech, /en-IN/);
      assert.ok(!existsSync(out));
    });
  }

  // The lookup of one locale fails for the last of them, so the reason cannot name another.
  for (const [method, failsFor, subject] of [
    ["installedVoices", undefined, /for vi-VN, en-US, en-IN:/],
    ["defaultVoice", "en-IN", /for en-IN:/],
  ]) {
    it(`names the locale and the reason when ${method} fails`, () => {
      const fake = fakeSpeech();
      const speech = {
        ...fake,
        [method]: (locale) => {
          if (locale === failsFor) throw toolError("no developer tools");
          return fake[method](locale);
        },
      };
      const out = join(scratch(), "new");
      const result = audio(out, { speech });
      refused(result, /no developer tools$/);
      assert.match(result.err, subject);
      assert.ok(!existsSync(out));
    });
  }

  const failures = [
    ["the speech tool fails", () => { throw toolError("tool broke\nmore detail"); }, /tool broke$/],
    [
      "the speech tool runs out of time after a warning",
      () => {
        throw Object.assign(toolError("a warning"), { code: "ETIMEDOUT", message: "spawnSync tool ETIMEDOUT" });
      },
      /spawnSync tool ETIMEDOUT$/,
    ],
    ["the file is cut short", ({ file }) => writeFileSync(file, wav(8).subarray(0, -8))],
    ["the speech tool writes no file", () => {}],
    ["the file holds only a header", ({ file }) => writeFileSync(file, wav(0))],
    ["the file is not audio", ({ file }) => writeFileSync(file, "x".repeat(100))],
  ];
  for (const [name, fault, reason = /en_us_002/] of failures) {
    it(`names the run and leaves no index when ${name}, also after a good start`, () => {
      const out = scratch();
      assert.equal(audio(out).status, 0);
      const speech = fakeSpeech({
        write: (request) =>
          request.file.endsWith("en_us_002.wav") ? fault(request) : writeFileSync(request.file, wav(8)),
      });
      const result = audio(out, { speech });
      refused(result, /en_us_002/);
      assert.match(result.err, reason);
      assert.ok(!result.err.includes("\n"), result.err);
      assert.ok(!existsSync(join(out, "index.tsv")));
    });
  }
});

describe("the macOS speech system", () => {
  function recorded(replies) {
    const calls = [];
    const exec = (tool, args, options) => {
      calls.push({ tool, args, input: options.input });
      return replies[tool] ?? "";
    };
    return { calls, speech: macSpeech(exec) };
  }

  it("asks for the default voice of each locale once", () => {
    const { calls, speech } = recorded({ "/usr/bin/swift": "vi-VN\tVoice A\nen-US\tVoice B\nen-IN\t\n" });
    assert.deepEqual(
      ["vi-VN", "en-US", "en-IN"].map((locale) => speech.defaultVoice(locale)),
      ["Voice A", "Voice B", null],
    );
    assert.equal(calls.length, 1);
    for (const locale of Object.keys(VOICES)) assert.ok(calls[0].input.includes(`"${locale}"`), locale);
  });

  it("reads names with spaces and brackets from the installed voice list", () => {
    const list = "Voice (English (US)) en_US    # Hello\nVoice Two          en_IN    # Hi\nnoise\n";
    const { calls, speech } = recorded({ "/usr/bin/say": list });
    assert.deepEqual(speech.installedVoices(), [
      { name: "Voice (English (US))", locale: "en-US" },
      { name: "Voice Two", locale: "en-IN" },
    ]);
    assert.deepEqual(calls[0].args, ["-v", "?"]);
  });

  it("asks for mono 16 kHz float WAV and sends the text as input, not as an argument", () => {
    const { calls, speech } = recorded({});
    speech.synthesize({ voice: "Voice A", text: "-o /tmp/x", file: "/tmp/a.wav" });
    assert.deepEqual(calls[0], {
      tool: "/usr/bin/say",
      args: ["-v", "Voice A", "--file-format=WAVE", "--data-format=LEF32@16000", "--channels=1", "-o", "/tmp/a.wav", "-f", "-"],
      input: "-o /tmp/x",
    });
  });
});

describe("this repository", () => {
  it("passes the check with its committed files", () => {
    const result = command(["check"], { root: REPO });
    assert.deepEqual([result.status, result.err], [0, ""]);
    assert.match(result.out[0], /^fixtures: files (\d+), README rows \1$/);
  });

  it("runs the check and these tests in the quick gate", () => {
    const gate = readFileSync(join(REPO, "scripts/check.sh"), "utf8");
    const quick = gate.slice(gate.indexOf("run_quick() {"), gate.indexOf("\n}", gate.indexOf("run_quick() {")));
    assert.match(quick, /^ {2}run_step "fixtures check" node node scripts\/fixtures\.mjs check$/m);
    assert.match(quick, /^ {2}run_step "fixtures self-test" node node --test scripts\/fixtures\.test\.mjs$/m);
  });
});
