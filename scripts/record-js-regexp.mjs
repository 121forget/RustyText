// Records JavaScript RegExp.test() behaviour for the native matcher regression.
// Usage: node scripts/record-js-regexp.mjs > crates/rustytext-core/tests/fixtures/js_regexp_cases.json
// Each case is recorded against the same V8 engine bundled with Node 22.

const cases = [];
const add = (pattern, flags, text) => cases.push({ pattern, flags, text });

// Literals, anchors, classes, quantifiers.
add("hello", "", "hello world");
add("hello", "", "Hello world");
add("^hello", "", "hello world");
add("^hello", "", "say hello");
add("world$", "", "hello world");
add("world$", "", "worlds");
add("^$", "", "");
add("^$", "m", "a\n\nb");
add("^b$", "m", "a\nb\nc");
add("^b$", "m", "a\nb");
add("a$", "", "a\n");
add("a$", "m", "a\nb");
add("^a", "m", "b\na");
add("\\d+", "", "abc123def");
add("\\d+", "", "abc");
add("[a-z]+", "", "ABCdef");
add("[a-z]+", "i", "ABCdef");
add("[^0-9]+", "", "12ab34");
add("a.c", "", "abc");
add("a.c", "", "a\nc");
add("a.c", "s", "a\nc");
add("a.c", "m", "a\nc");
add("a{2,3}", "", "aaaa");
add("a+?", "", "aaaa");
add("a*", "", "bbb");
add("colou?r", "", "color colour");
add("(?:ab)+", "", "ababab");
add("(cat|dog)", "", "hotdog");
add("(?:cat|dog)s?", "", "dogs");

// Sticky and global flags (`test` only depends on sticky anchoring at lastIndex=0).
add("a", "y", "a");
add("a", "y", "ba");
add("^a", "y", "a");
add("a+", "y", "aaab");
add("a+", "gy", "baaa");
add("a", "g", "ba");
add("a", "d", "a");
add("\\u4e2d", "", "abc中def");
add("\\u4e2d", "u", "abc中def");
add("\\u{1F600}", "u", "x😀y");
add("\\p{L}+", "u", "123中文abc");
add("\\p{Script=Han}+", "u", "abc中文");
add("\\P{L}+", "u", "abc123");

// Escapes and character classes.
add("\\w+", "", "hello_world-42");
add("\\W+", "", "hello world");
add("\\bworld\\b", "", "hello world!");
add("\\bworld\\b", "", "hello worlds");
add("\\s+", "", "a \t\nb");
add("a\\tb", "", "a\tb");
add("a\\tb", "", "a b");
add("\\$\\d+\\.\\d{2}", "", "price $12.50!");
add("[\\]\\[]+", "", "a[]]b");
add("[.]", "", "a.b");
add("\\x41", "", "ABC");
add("\\cA", "", "\u0001");
add("a\\/b", "", "a/b");

// Lookaround and backreferences.
add("foo(?=bar)", "", "foobar");
add("foo(?=bar)", "", "foobaz");
add("foo(?!bar)", "", "foobaz");
add("foo(?!bar)", "", "foobar");
add("(?<=foo)bar", "", "foobar");
add("(?<=foo)bar", "", "bazbar");
add("(?<!foo)bar", "", "bazbar");
add("(?<!foo)bar", "", "foobar");
add("(?<=a+)b", "", "aaab");
add("(?<=a{2})b", "", "aab");
add("(\\w)\\1", "", "hello");
add("(\\w)\\1", "", "abc");
add("(?<word>\\w+)-\\k<word>", "", "abc-abc");
add("(?<word>\\w+)-\\k<word>", "", "abc-def");
add("(a)?b\\1", "", "b");
add("(a)?b\\1", "", "aba");
add("(a|b)+\\1", "", "aba");
add("^.*$", "", "line1\nline2");
add("^.*$", "s", "line1\nline2");
add("^.+$", "m", "a\nb\nc");

// Literal braces, slash, unicode text, CRLF.
add("a{1}", "", "a");
add("\\{\\}", "", "{}");
add("中文", "", "测试中文文本");
add("\\p{Han}", "", "中");
add("a b", "", "a b");
add("a b", "", "a  b");
add("[A-Z]{2,}-\\d{3}", "", "ab-CD-123");
add("(?:)", "", "anything");
add("()", "", "");
add("^\\s*$", "", "   \t");
add("^\\s*$", "", "  x ");

// CRLF/newline edge cases with dot and anchors.
add("a$", "", "a\r\n");
add("a$", "m", "x\na\r\ny");
add("^b", "m", "a\r\nb");
add("a.b", "s", "a\r\nb");
add("\\r?\\n", "", "a\r\nb");

const out = cases.map(({ pattern, flags, text }) => {
  let expected;
  try {
    expected = new RegExp(pattern, flags).test(text);
  } catch (error) {
    expected = { error: String(error) };
  }
  return { pattern, flags, text, expected };
});
process.stdout.write(JSON.stringify(out, null, 2) + "\n");
