import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { annotateDiff, indexDiff } from '../src/diff.ts';

const DIFF = `diff --git a/src/app.ts b/src/app.ts
index 1111111..2222222 100644
--- a/src/app.ts
+++ b/src/app.ts
@@ -1,4 +1,5 @@
 import x from 'x';
-const a = 1;
+const a = 2;
+const b = 3;

 export { a };
@@ -10,2 +11,2 @@ function f() {
--- not a header, a removed line starting with "-- "
+++ not a header either
 }
diff --git a/old.txt b/old.txt
deleted file mode 100644
index 3333333..0000000
--- a/old.txt
+++ /dev/null
@@ -1,2 +0,0 @@
-one
-two
diff --git a/new.md b/new.md
new file mode 100644
index 0000000..4444444
--- /dev/null
+++ b/new.md
@@ -0,0 +1 @@
+hello
\\ No newline at end of file
diff --git a/logo.png b/logo.png
new file mode 100644
index 0000000..5555555
Binary files /dev/null and b/logo.png differ
diff --git "a/caf\\303\\251 menu.txt" "b/caf\\303\\251 menu.txt"
index 6666666..7777777 100644
--- "a/caf\\303\\251 menu.txt"
+++ "b/caf\\303\\251 menu.txt"
@@ -3 +3 @@
-espresso
+latte
`;

describe('indexDiff', () => {
  const index = indexDiff(DIFF);

  it('records new-side lines for added and context lines', () => {
    const app = index.get('src/app.ts');
    assert.ok(app);
    assert.deepEqual([...app.right].sort((a, b) => a - b), [1, 2, 3, 4, 5, 11, 12]);
  });

  it('records old-side lines for removed and context lines', () => {
    const app = index.get('src/app.ts')!;
    assert.deepEqual([...app.left].sort((a, b) => a - b), [1, 2, 3, 4, 10, 11]);
  });

  it('does not mistake hunk content that looks like ---/+++ for file headers', () => {
    assert.equal(index.has('not a header, a removed line starting with "-- "'), false);
    assert.equal(index.size, 4);
  });

  it('indexes deleted files by their old path on the LEFT side', () => {
    assert.deepEqual([...index.get('old.txt')!.left], [1, 2]);
    assert.equal(index.get('old.txt')!.right.size, 0);
  });

  it('handles new files and "no newline" markers', () => {
    assert.deepEqual([...index.get('new.md')!.right], [1]);
  });

  it('decodes quoted paths with octal escapes', () => {
    assert.deepEqual([...index.get('café menu.txt')!.right], [3]);
  });
});

describe('annotateDiff', () => {
  const annotated = annotateDiff(DIFF);

  it('labels files and numbers every line with old and new line numbers', () => {
    assert.match(annotated, /=== FILE: src\/app\.ts\n/);
    assert.match(annotated, /\n {5}2 {8}\|-const a = 1;\n/);
    assert.match(annotated, /\n {12}2 \|\+const a = 2;\n/);
    assert.match(annotated, /\n {5}1 {6}1 \| import x from 'x';\n/);
  });

  it('marks new, deleted and binary files', () => {
    assert.match(annotated, /=== FILE: old\.txt \(deleted\)/);
    assert.match(annotated, /=== FILE: new\.md \(new file\)/);
    assert.match(annotated, /Binary files \/dev\/null and b\/logo\.png differ/);
  });

  it('drops git index noise', () => {
    assert.doesNotMatch(annotated, /^index /m);
    assert.doesNotMatch(annotated, /^diff --git/m);
  });
});
