# Changelog for Clonk

## [Unreleased]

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
