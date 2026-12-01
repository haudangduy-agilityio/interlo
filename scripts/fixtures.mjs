import { execFileSync } from "node:child_process";
import {
  existsSync,
  lstatSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const REPOSITORY = join(dirname(fileURLToPath(import.meta.url)), "..");
const READING_LIST = "docs/m0/reading-list.md";
const README = "fixtures/README.md";
const EXPECTED = "fixtures/speech/expected.tsv";
const USAGE = "usage: node scripts/fixtures.mjs check | expected | audio --out <folder>";

/** A refusal that the user can act on. Its message is one line. */
class FixtureError extends Error {}

function refuse(reason) {
  throw new FixtureError(reason);
}

// The strict form of the reading list: one entry per ID prefix.
const TABLES = {
  vi: { id: /^vi_\d{3}$/, columns: ["id", "kind", "text"], allowed: { kind: ["technical", "mixed"] } },
  en: { id: /^en_\d{3}$/, columns: ["id", "text"], allowed: {} },
  term: { id: /^term_\d{2}$/, columns: ["id", "policy", "text"], allowed: { policy: ["keep"] } },
  clip: {
    id: /^clip_\d{3}$/,
    columns: ["id", "language", "kind", "text"],
    allowed: { language: ["vi", "en"], kind: ["plain", "cross"] },
  },
};

function idRow(line) {
  const row = line.trim();
  if (!row.startsWith("|")) return null;
  const cells = row.slice(1, row.endsWith("|") ? -1 : undefined).split("|").map((cell) => cell.trim());
  const prefix = /^(vi|en|term|clip)_/.exec(cells[0])?.[1];
  return prefix ? { prefix, cells } : null;
}

function parseRow({ prefix, cells }) {
  const table = TABLES[prefix];
  const id = cells[0];
  if (!table.id.test(id)) refuse(`reading list: ${id} is not a valid ID`);
  if (cells.length !== table.columns.length) {
    refuse(`reading list: ${id} has ${cells.length} cells, expected ${table.columns.length}`);
  }
  if (cells.includes("")) refuse(`reading list: ${id} has an empty cell`);
  if (cells.some((cell) => cell.includes("\t"))) refuse(`reading list: ${id} holds a tab`);
  const entry = Object.fromEntries(table.columns.map((column, i) => [column, cells[i]]));
  for (const [column, values] of Object.entries(table.allowed)) {
    if (!values.includes(entry[column])) {
      refuse(`reading list: ${id} has the ${column} "${entry[column]}", expected ${values.join(" or ")}`);
    }
  }
  return entry;
}

function expectCount(name, rows, count) {
  if (rows.length !== count) refuse(`reading list: ${name}: ${rows.length}, expected ${count}`);
}

/** Reads the ID rows of the reading list, each table sorted by ID. */
export function parseReadingList(text) {
  const tables = { vi: [], en: [], term: [], clip: [] };
  const seen = new Set();
  for (const line of text.split(/\r?\n/)) {
    const row = idRow(line);
    if (!row) continue;
    const entry = parseRow(row);
    if (seen.has(entry.id)) refuse(`reading list: ${entry.id} appears twice`);
    seen.add(entry.id);
    tables[row.prefix].push(entry);
  }
  const { vi, en, term: terms, clip: clips } = tables;
  expectCount("Vietnamese sentences", vi, 30);
  expectCount("technical Vietnamese sentences", vi.filter((row) => row.kind === "technical"), 20);
  expectCount("English sentences", en, 10);
  expectCount("terms", terms, 20);
  expectCount("clips", clips, 40);
  expectCount("Vietnamese clips", clips.filter((row) => row.language === "vi"), 20);
  // The term order is the order of the term table; every other table is read in ID order.
  for (const rows of [vi, en, clips]) rows.sort((a, b) => a.id.localeCompare(b.id));
  return { vi, en, terms, clips };
}

const escapePattern = (text) => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

/** The terms that `text` holds as whole words, ignoring case, in term-table order. */
function termsIn(text, terms) {
  return terms
    .map((term) => term.text)
    .filter((term) =>
      new RegExp(`(?<![\\p{L}\\p{N}])${escapePattern(term)}(?![\\p{L}\\p{N}])`, "iu").test(text),
    );
}

const VIETNAMESE_LOCALE = "vi-VN";

// The accent groups of the English sentences, with the locale whose system voice reads each
// one. No system voice speaks the `vn` group, so its runs have no audio: they are read live.
const US_GROUP = { group: "us", locale: "en-US" };
const GROUPS = [
  US_GROUP,
  { group: "in", locale: "en-IN" },
  { group: "vn", locale: null },
];

/** One speech run per text and accent group, in the order of the expected file. */
export function speechRuns({ vi, en, terms, clips }) {
  const speechRun = (row, fields) => ({
    runId: row.id,
    textId: row.id,
    group: "none",
    locale: VIETNAMESE_LOCALE,
    ...fields,
    text: row.text,
    terms: termsIn(row.text, terms),
  });
  return [
    ...vi.map((row) => speechRun(row, { language: "vi", kind: row.kind })),
    ...GROUPS.flatMap(({ group, locale }) =>
      en.map((row) =>
        speechRun(row, {
          runId: row.id.replace("en_", `en_${group}_`),
          language: "en",
          group,
          locale,
          kind: "sentence",
        }),
      ),
    ),
    // Vietnamese clips first, then English clips, each in ID order.
    ...["vi", "en"].flatMap((language) =>
      clips
        .filter((row) => row.language === language)
        .map((row) =>
          speechRun(row, {
            language,
            ...(language === "en" ? US_GROUP : {}),
            kind: row.kind,
          }),
        ),
    ),
  ];
}

const EXPECTED_COLUMNS = [
  "run_id",
  "text_id",
  "language",
  "accent_group",
  "kind",
  "expected_terms",
  "audio",
];

const termList = (run) => (run.terms.length ? run.terms.join(";") : "-");

/** The text of `fixtures/speech/expected.tsv`. It holds no text of the reading list. */
export function expectedTsv(runs) {
  const rows = runs.map((run) => [
    run.runId,
    run.textId,
    run.language,
    run.group,
    run.kind,
    termList(run),
    run.locale ? "yes" : "no",
  ]);
  const text = [EXPECTED_COLUMNS, ...rows].map((row) => `${row.join("\t")}\n`).join("");
  if (!/^[\x09\x0a\x20-\x7e]*$/.test(text)) {
    refuse("reading list: a term is not ASCII, so the expected file cannot hold it");
  }
  return text;
}

const AUDIO_FILE = /\.(wav|aiff|aif|caf|mp3|m4a|flac|ogg|opus|pcm|raw)$/i;

// The columns of the table in the fixture README, with the values each one accepts.
const README_HEADER = "| File | Source | Consent | Accent group |";
const SOURCES = ["synthetic", "text"];
const CONSENT = "not needed: no recorded voice";

function isAccentGroups(value) {
  if (value === "none") return true;
  const groups = value.split(",").map((group) => group.trim());
  const known = GROUPS.map(({ group }) => group);
  return new Set(groups).size === groups.length && groups.every((group) => known.includes(group));
}

/** The files and the symbolic links under `folder`. `.DS_Store` is not a fixture. */
function walk(folder, found = { files: [], links: [] }) {
  for (const entry of readdirSync(folder, { withFileTypes: true })) {
    const path = join(folder, entry.name);
    if (entry.isSymbolicLink()) found.links.push(path);
    else if (entry.isDirectory()) walk(path, found);
    else if (entry.name !== ".DS_Store") found.files.push(path);
  }
  return found;
}

/** The cells of each row of the README table, or null when there is no table. */
function readmeRows(text) {
  const lines = text.split(/\r?\n/).map((line) => line.trim());
  const header = lines.indexOf(README_HEADER);
  if (header === -1) return null;
  const rows = [];
  // The line after the header is the separator.
  for (const line of lines.slice(header + 2)) {
    if (!line.startsWith("|")) break;
    rows.push(line.replace(/^\||\|$/g, "").split("|").map((cell) => cell.trim()));
  }
  return rows;
}

function rowProblems([file, source, consent, groups, ...extra]) {
  if (groups === undefined || extra.length) return [`the row of ${file} does not have 4 cells`];
  const problems = [];
  if (!SOURCES.includes(source)) problems.push(`${file} has the source "${source}"`);
  if (consent !== CONSENT) problems.push(`${file} has the consent "${consent}"`);
  if (!isAccentGroups(groups)) problems.push(`${file} has the accent group "${groups}"`);
  return problems;
}

/** Every file under `fixtures/` has one README row, and every row has its file. */
function checkReadme(root, files) {
  const rows = readmeRows(readFileSync(join(root, README), "utf8"));
  if (!rows) return { count: 0, problems: [`${README} has no table "${README_HEADER}"`] };
  const problems = [];
  const listed = new Set();
  for (const cells of rows) {
    const file = cells[0].replaceAll("`", "");
    problems.push(...rowProblems([file, ...cells.slice(1)]).map((text) => `${README}: ${text}`));
    if (listed.has(file)) problems.push(`${README}: ${file} has a second row`);
    if (!files.includes(file)) problems.push(`${README}: the row ${file} has no file`);
    listed.add(file);
  }
  for (const file of files.filter((name) => !listed.has(name))) {
    problems.push(`fixtures/${file} has no row in ${README}`);
  }
  return { count: rows.length, problems };
}

function isText(bytes) {
  if (bytes.includes(0)) return false;
  try {
    new TextDecoder("utf-8", { fatal: true }).decode(bytes);
    return true;
  } catch {
    return false;
  }
}

/** No audio file is tracked, and every fixture is a text file. */
function checkNoAudio(root, paths, trackedFiles) {
  const problems = trackedFiles
    .filter((path) => AUDIO_FILE.test(path))
    .map((path) => `${path} is an audio file tracked by git`);
  for (const path of paths) {
    const name = relative(root, path);
    if (AUDIO_FILE.test(name)) problems.push(`${name} has an audio extension`);
    else if (!isText(readFileSync(path))) problems.push(`${name} is not text`);
  }
  return problems;
}

const readRuns = (root) => speechRuns(parseReadingList(readFileSync(join(root, READING_LIST), "utf8")));

function checkExpected(root) {
  const expected = Buffer.from(expectedTsv(readRuns(root)));
  const path = join(root, EXPECTED);
  if (!existsSync(path)) return [`${EXPECTED} is missing`];
  if (readFileSync(path).equals(expected)) return [];
  return [`${EXPECTED} differs from the output of "node scripts/fixtures.mjs expected"`];
}

/** Every fault of the fixture folder, and the two numbers that must be equal. */
function checkRepository(root, trackedFiles) {
  const folder = join(root, "fixtures");
  const { files, links } = walk(folder);
  const names = files.map((path) => relative(folder, path));
  const readme = checkReadme(root, names);
  const problems = [
    ...links.map((path) => `${relative(root, path)} is a symbolic link`),
    ...readme.problems,
    ...checkNoAudio(root, files, trackedFiles),
  ];
  try {
    problems.push(...checkExpected(root));
  } catch (error) {
    if (!(error instanceof FixtureError)) throw error;
    problems.push(error.message);
  }
  return { files: names.length, rows: readme.count, problems };
}

export function gitTrackedFiles(root) {
  const list = execFileSync("git", ["ls-files", "-z"], {
    cwd: root,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  });
  return list.split("\0").filter(Boolean);
}

const INDEX = "index.tsv";
const INDEX_COLUMNS = [
  "file",
  "run_id",
  "source",
  "consent",
  "accent_group",
  "language",
  "text",
  "expected_terms",
];

/** What is at `path`, or null when nothing is. Any other failure is a refusal. */
function entryAt(path) {
  try {
    return lstatSync(path);
  } catch (error) {
    // ENOTDIR: a part of the path is a file, so nothing is there.
    if (error.code === "ENOENT" || error.code === "ENOTDIR") return null;
    return refuse(`the path ${path} cannot be checked: ${error.code}`);
  }
}

/** The resolved output folder, after proof that it is not inside a git working tree. */
function outputFolder(path) {
  const target = resolve(path);
  let existing = target;
  while (!entryAt(existing)) existing = dirname(existing);
  let real;
  try {
    real = realpathSync(existing);
  } catch {
    refuse(`the output folder cannot be created: ${existing} is a link to nothing`);
  }
  for (let folder = real; ; folder = dirname(folder)) {
    if (entryAt(join(folder, ".git"))) refuse(`the output is inside a git working tree: ${folder}`);
    if (dirname(folder) === folder) return join(real, relative(existing, target));
  }
}

/** A file that the command writes must not lead somewhere else. */
function checkTargets(folder, names) {
  for (const name of names) {
    const entry = entryAt(join(folder, name));
    if (entry && (entry.isSymbolicLink() || entry.isDirectory())) {
      refuse(`${name} in the output folder is a link or a folder`);
    }
  }
}

/**
 * The reason that a tool gave. Node puts the command line before it in the message. A tool
 * that ran out of time may have written only a warning, so Node's reason is used then.
 */
const toolReason = (error) =>
  ((error.code !== "ETIMEDOUT" && error.stderr?.trim()) || error.message).split("\n")[0];

/**
 * The default voice of each locale. The speech tool exits with success on a voice it does
 * not have and speaks with another one, so each name must be in the installed list.
 */
function voicesFor(locales, speech) {
  const ask = (subject, question) => {
    try {
      return question();
    } catch (error) {
      return refuse(`no voice for ${subject}: the voice lookup failed: ${toolReason(error)}`);
    }
  };
  // The voice list serves every locale, so its failure names them all.
  const installed = ask(locales.join(", "), () => speech.installedVoices());
  return new Map(
    locales.map((locale) => {
      const name = ask(locale, () => speech.defaultVoice(locale));
      if (!installed.some((voice) => voice.name === name && voice.locale === locale)) {
        refuse(`no installed default voice for ${locale}; nothing was downloaded`);
      }
      return [locale, name];
    }),
  );
}

/** The length of the audio in a WAV file; zero when there is no file or no audio. */
function wavAudioBytes(path) {
  if (!existsSync(path)) return 0;
  const bytes = readFileSync(path);
  if (bytes.toString("latin1", 0, 4) !== "RIFF" || bytes.toString("latin1", 8, 12) !== "WAVE") return 0;
  for (let at = 12; at + 8 <= bytes.length; ) {
    const size = bytes.readUInt32LE(at + 4);
    if (bytes.toString("latin1", at, at + 4) === "data") return Math.min(size, bytes.length - at - 8);
    // A chunk of odd size is followed by one padding byte.
    at += 8 + size + (size % 2);
  }
  return 0;
}

function speak(run, file, voice, speech) {
  // A file left by an earlier start must not pass for the result of this one.
  rmSync(file, { force: true });
  try {
    speech.synthesize({ voice, text: run.text, file });
  } catch (error) {
    refuse(`${run.runId}: the speech tool failed: ${toolReason(error)}`);
  }
  if (wavAudioBytes(file) === 0) refuse(`${run.runId}: the speech tool left no audio`);
}

/** Writes one audio file per speech run that has a voice, and the index of those files. */
function makeAudio(root, out, speech) {
  const folder = outputFolder(out);
  const runs = readRuns(root).filter((run) => run.locale);
  const fileOf = (run) => `${run.runId}.wav`;
  checkTargets(folder, [...runs.map(fileOf), INDEX]);
  const voices = voicesFor([...new Set(runs.map((run) => run.locale))], speech);
  try {
    mkdirSync(folder, { recursive: true });
  } catch (error) {
    refuse(`the output folder cannot be created: ${error.message}`);
  }
  // The index appears only after every file is written.
  const index = join(folder, INDEX);
  rmSync(index, { force: true });
  const rows = runs.map((run) => {
    speak(run, join(folder, fileOf(run)), voices.get(run.locale), speech);
    return [fileOf(run), run.runId, "synthetic", CONSENT, run.group, run.language, run.text, termList(run)];
  });
  const lines = [INDEX_COLUMNS, ...rows].map((row) => `${row.join("\t")}\n`);
  writeFileSync(index, lines.join(""), { flag: "wx" });
  return { files: runs.length, rows: rows.length };
}

// The default voice of each locale, asked from the speech framework of macOS.
const LOCALES = [VIETNAMESE_LOCALE, ...GROUPS.map(({ locale }) => locale).filter(Boolean)];
const VOICE_LOOKUP = `import AVFoundation
for locale in [${LOCALES.map((locale) => `"${locale}"`).join(", ")}] {
  print("\\(locale)\\t\\(AVSpeechSynthesisVoice(language: locale)?.name ?? "")")
}
`;

const SPEECH_TIMEOUT_MS = 120_000;

// A line of the voice list: the name, the locale, then a sample sentence after "#".
const VOICE_LINE = /^(.+?)\s+([a-z]{2})_([A-Z]{2})\s+#/;

/** The speech system of macOS. A tool starts without a shell; text goes in as its input. */
export function macSpeech(exec = execFileSync) {
  const run = (tool, args, input) =>
    exec(tool, args, { input, encoding: "utf8", stdio: "pipe", timeout: SPEECH_TIMEOUT_MS });
  let defaults;
  return {
    defaultVoice(locale) {
      defaults ??= new Map(
        run("/usr/bin/swift", ["-"], VOICE_LOOKUP)
          .split("\n")
          .map((line) => line.split("\t")),
      );
      return defaults.get(locale) || null;
    },
    installedVoices: () =>
      run("/usr/bin/say", ["-v", "?"])
        .split("\n")
        .map((line) => VOICE_LINE.exec(line))
        .filter(Boolean)
        .map(([, name, language, region]) => ({ name, locale: `${language}-${region}` })),
    synthesize({ voice, text, file }) {
      const format = ["--file-format=WAVE", "--data-format=LEF32@16000", "--channels=1"];
      run("/usr/bin/say", ["-v", voice, ...format, "-o", file, "-f", "-"], text);
    },
  };
}

/** Runs one command and returns its exit code. `deps` replaces the system in tests. */
export function main(argv, deps = {}) {
  const { root = REPOSITORY, out = console.log, err = console.error } = deps;
  const fail = (reason) => err(`fixtures: ${reason.split("\n")[0]}`);
  const [name, flag, folder] = argv;
  try {
    if (name === "audio") {
      if (flag !== "--out" || !folder) refuse("audio needs --out <folder>");
      const { files, rows } = makeAudio(root, folder, deps.speech ?? macSpeech());
      out(`audio: files ${files}, index rows ${rows}`);
      return 0;
    }
    if (name === "expected") {
      out(expectedTsv(readRuns(root)).slice(0, -1));
      return 0;
    }
    if (name === "check") {
      const { trackedFiles = gitTrackedFiles } = deps;
      const { files, rows, problems } = checkRepository(root, trackedFiles(root));
      out(`fixtures: files ${files}, README rows ${rows}`);
      problems.forEach(fail);
      return problems.length ? 1 : 0;
    }
  } catch (error) {
    fail(error.message);
    return 1;
  }
  err(USAGE);
  return 64;
}

if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main(process.argv.slice(2));
}
