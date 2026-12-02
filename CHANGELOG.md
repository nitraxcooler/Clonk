# Changelog for Clonk

## [Unreleased]

### Nested conditionals and elif (2026-12-02)

- `if` blocks now accept `elif COND; then ...` chains, with the first true
  clause running and a final `else` acting as the fallback
- `if` constructs can now be nested, including inside other branches and in
  both single-line and multi-line forms
- Control keywords are normalized into standalone statements before parsing,
  so inline commands after `then`/`else`/`fi` behave like commands on their
  own lines
- `fi` followed directly by a control operator is still not parsed as a
  compound command; separate trailing commands with `;`
- QEMU verified the expanded `test_if.py` regression, covering elif chains,
  inline and multi-line nesting, and the existing pipeline/redirection cases

### Conditional blocks in the shell (2026-12-02)

- Added `if COND; then CMD...; else CMD...; fi` in both single-line and
  multi-line forms; the multi-line form uses the `> ` continuation prompt
- Conditions and branch bodies run through the normal command line path, so
  they support pipelines, redirection, `test`, and `&&`/`||`
- `if` sets the shell exit status from the last command it runs, or zero when
  no branch command executes
- Nested `if`, `elif`, and operators following `fi` are not supported yet and
  report an explicit error rather than misparsing
- QEMU verified the feature with `test_if.py`; all 19 regression scripts pass

### Shell exit status and control flow (2026-12-02)

- Added a persistent shell exit status: successful commands reset it to zero,
  while filesystem/redirection errors, usage errors, unknown commands, and
  `false` set it non-zero
- Added `test EXPR` and `[ EXPR ]` with `-e`, `-f`, `-d`, `-z`, `-n`, string
  `=`/`!=`, integer `-eq`/`-ne`/`-lt`/`-le`/`-gt`/`-ge`, single-string truth,
  and `!` negation
- Added top-level `;`, `&&`, and `||` chaining with short-circuit behavior;
  each segment still supports pipelines and `<`, `>`, `>>` redirection
- `exec` now propagates the waited child's exit status, including status 42
  from `EXIT.ELF`
- `true` and `false` now set status 0 and 1 instead of being placeholders
- QEMU verified the work with `test_parity7.py` and
  `test_shell_exec_status.py`; all 18 regression scripts pass and both
  boot-time self-tests still pass on ClonkFS and FAT32/AHCI

### Numeric and path inspection utilities (2026-12-02)

- Added `factor NUMBER...` with trial division up to 10^12
- Added `expr A OP B` integer arithmetic/comparisons and `expr length STRING`
- Added `od [-c] [FILE]` for octal or character byte dumps
- Added `realpath PATH...` and `unlink FILE`
- QEMU verified the batch with `test_parity6.py`; all 16 regression scripts pass

### Unix parity options for filtering and sorting (2026-12-02)

- Added `grep` options `-i`, `-v`, `-n`, `-c`, and `-l`, including combined
  flags and multi-file `path:` prefixes
- Added `sort` options `-n`, `-r`, `-u`, and `-f`
- Added `uniq` options `-c`, `-d`, `-u`, and `-i`, with seven-character counts
- Extended `cut` with comma-separated field lists and ranges (`-f 1,3`, `-f 2-4`)
  and a `-s` option to skip lines without the delimiter
- QEMU verified the batch with `test_parity5.py`; all 15 regression scripts pass

### Kernel ABI: descriptors, pipes, processes, and time (2026-11-30)

- Added syscalls 19-25: `PIPE`, `DUP2`, `READ_FD`, `WRITE_FD`, `GETPROCS`,
  `KILL`, and `GETTIME`
- Generalized the kernel descriptor table to 16 entries with fd 1/2/3 reserved
  for standard input/output/error; filesystem and pipe descriptors start at fd 4
- Added reference-counted file descriptions, bounded 4 KiB nonblocking kernel
  pipes, and descriptor inheritance on `SPAWN`
- Added `CLONK_FS_OPEN_APPEND` and wired the shell's `>>` redirection to it
- Added process snapshots and terminate-only `KILL`; `ps` and `kill` are now
  available in `/init`, along with a no-wait `spawn` command
- Added `date` using the Limine boot timestamp plus 100 Hz PIT ticks
- Added `<`, `>`, `>>`, and `|` to `/init`; pipelines run stages sequentially and
  standard descriptors are restored after each command line
- Made `cat`, `wc`, `grep`, `head`, `tail`, `sort`, `uniq`, `rev`, `nl`,
  `strings`, `tr`, and `cut` read standard input when no file is supplied
- Corrected the keyboard driver so Shift produces punctuation (`>`, `<`, `|`,
  etc.) in addition to uppercase letters
- Added a tiny `IDLE.ELF` fixture for exercising `ps` and `kill`
- QEMU verified the new ABI with `test_abi.py`; all ten pre-existing regression
  scripts still pass

### Unix parity utilities: time, waiting, and byte inspection (2026-11-30)

- Added `uptime`, `sleep SECONDS`, `tee [-a] FILE...`, and `hexdump [FILE]` to
  `/init`
- `sleep` waits on real `GETTIME` PIT ticks and yields while waiting; it does
  not use a fabricated delay
- `tee` supports append mode through `CLONK_FS_OPEN_APPEND` and chunks writes
  to the kernel's 512-byte transfer limit
- `hexdump` uses a `hexdump -C`-style 16-byte layout with a final length line
  and reads stdin when no file is given
- Corrected `date` and `uptime` to zero-pad time fields (`01`, not ` 1`)
- QEMU verified the utilities with `test_parity2.py`; all 12 regression scripts
  pass

### Unix parity utilities: line comparison and text shaping (2026-11-30)

- Added `comm FILE1 FILE2`, `join FILE1 FILE2`, `fold [-w WIDTH] [FILE]`, and
  `expand [-t TABSTOP] [FILE]` to `/init`
- `comm` and `join` work on sorted files and reuse the existing line parser;
  `join` is one-to-one on the first blank-delimited field
- `fold` is a byte fold with a default width of 80; `expand` uses tab stops with
  a default of 8 and resets columns at newlines
- Both new shaping commands read stdin when no file is given
- QEMU verified the batch with `test_parity3.py`; all 13 regression scripts pass

### Shell-only parity and filesystem correctness fixes (2026-12-01)

- Added `tac [FILE]`, `paste FILE1 FILE2`, `unexpand [-t TABSTOP] [FILE]`, and
  no-output `true`/`false` placeholders to `/init`
- Fixed the `/init` filesystem self-test closing unused descriptor slots, which
  made it always report failure
- Fixed FAT32 lookups for directory entries beyond the first cluster:
  `find_ctx` now stores the directory's base cluster, so unlink and other
  directory operations no longer fail with I/O error
- Both boot-time self-tests now pass on ClonkFS and FAT32/AHCI
- QEMU verified the batch with `test_parity4.py`; all 14 regression scripts pass

### Expanded Userspace Commands (2026-11-30)

- Added `uname`, `printf`, `seq`, `wc`, `head`, `tail`, `grep`, `sort`, `uniq`,
  `rev`, `nl`, `strings`, `tr`, `cut`, `diff`, `basename`, `dirname`, `cp`,
  `mv`, `mkdir -p`, `rm -r`, and `history` to the `/init` shell
- Added `echo -n`, multi-file `cat`, and `cd -`; commands resolve relative paths
  against the calling process's current directory
- Recursive removal snapshots directory entries before deleting them so VFS
  directory iteration is not invalidated while entries are removed
- Updated `help` and documented that pipes, redirection, users/permissions,
  signals, job control, networking, regular expressions, and external binaries
  remain unavailable until the corresponding kernel ABI work is done
- QEMU verified the command batch on the ClonkFS root, then reran the argv,
  per-process CWD, relative-path, scheduler, and virtual-terminal regressions

### Virtual Terminals (2026-11-30)

- Added four framebuffer virtual terminals with independent character grids and cursor state
- `tty1` hosts boot/kernel output and the kernel shell; `tty2` hosts `/init`
- `F1` through `F4` switch the visible console and preserve each console's screen
- Keyboard queues and `READ` waiters are now per-console; children inherit their parent's console
- Userspace output and `clear` now target the calling process's console rather than whichever console is visible
- Input typed on the kernel console is preserved for the kernel shell after `/init` exits

### Superblock Validation (2026-11-30)

**ClonkFS Mount Failure Handling**

- **Strengthened superblock validation** to reject malformed ClonkFS images cleanly during boot
- **Magic word verification**: Rejects images with corrupted or invalid magic number in superblock header
- **Sector offset verification**: Rejects images where the sector field doesn't match expected value (4 sectors from Limine handoff)
- **Clean rejection messages**: When validation fails, ClonkFS reports specific failure reasons:
  - "ClonkFS mount failed: invalid magic" for magic word corruption
  - "ClonkFS mount failed: invalid superblock sector" for sector mismatch
- **Valid images continue to mount normally**: Only malformed/corrupted images are rejected

**QEMU Verification Tests Completed**

- Tested with valid ClonkFS image (2 MiB, exactly 2097152 bytes) - mounts successfully
- Tested with all-zeros superblock image - correctly rejected with "invalid magic"
- Tested with corrupted magic word images - correctly rejected
- Tested with sector-corrected but logically invalid images - handled gracefully
- Verified that normal boot path (without ClonkFS disk) continues to work

**Test Results Summary**

```
Valid ClonkFS image:      ROOTFS: ClonkFS mounted at / ✓
All-zeros superblock:     ROOTFS: ClonkFS mount failed ✓
Magic-word corruption:    ROOTFS: ClonkFS mount failed ✓
Sector validation errors:  Correctly detected and reported
```

**Files Modified**

- `src/fs/clonkfs.c`: Strengthened superblock validation in `clonkfs_mount()`

**Compatibility Notes**

- Only affects ClonkFS root filesystem mounting via AHCI
- Legacy FAT32 boot path continues to work unchanged
- Valid existing ClonkFS images continue to mount normally
- Corrupted or invalid images are rejected with helpful error messages

### Previous Changes

See git log for complete history.
