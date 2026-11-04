# Guest Kernel Parity Candidates

This page records the option analysis behind the runner-parity fragment, with the
decision and the reason for each option. The supported guest kernel is
`6.18.0-preloop3`, and the fragment the build reads is
`kernel/configs/preloop-x86_64-6.18.fragment`; [Guest Kernel Upgrade](guest-kernel-upgrade.md)
explains how it is checked. The decisions were made by diffing the GitHub-hosted
runner's kernel config against the config being ported. The runner's config is the
`linux-azure` 6.17.0-1020 build config from the `ubuntu-24.04` runner image
(`/lib/modules/6.17.0-1020-azure/build/.config`). The "exists in 6.1.175" column and the
preloop3/preloop4 references record the analysis tree and config, not a supported kernel.

## How the list was built

1. The runner config has 5,458 options set to `=m` or `=y`.
2. 1,777 of them are already `=y` in preloop3, and 747 do not exist in the
   6.1.175 Kconfig tree (renamed or added in 6.17). Both groups need no change.
3. The remaining 2,934 options exist in 6.1.175 and are not `=y` in preloop3. Most
   are hardware or platform drivers. Only the options in the three approved areas were tabled
   below; the rest are summarized under [Not tabled](#not-tabled).
4. Each tabled option was given a decision and a reason. Options that Kconfig cannot set
   directly were dropped (see [Kconfig test](#kconfig-test)).
5. `olddefconfig` was run on the preloop3 config with the chosen options applied, and every
   requested option was checked against the result.

The approved areas were (a) filesystems, (b) crypto and IPsec, and (c) netfilter and
networking. Hardware drivers and options with no use in a Firecracker guest were excluded.

## Summary

| Area | Set to `=y` | Not taken | Absent in 6.1 |
|---|---:|---:|---:|
| (a) Filesystems | 95 | 52 | 10 |
| (b) Crypto | 53 | 3 | 17 |
| (b) IPsec | 16 | 1 | 1 |
| (c) Networking and netfilter | 46 | 157 | 11 |
| **Total** | **210** | **213** | **39** |

`Set to =y` counts options that have a line in the fragment. `auto` marks an option that
Kconfig turns on by itself (`PNFS_FLEXFILE_LAYOUT`, see [Kconfig test](#kconfig-test)).

## Netfilter

No netfilter option was needed. Every Azure netfilter option that exists in 6.1 is already
`=y` on preloop3, so the only netfilter candidate, `NETFILTER_XT_TARGET_LED`, was excluded
because a Firecracker guest has no LED subsystem. The legacy iptables and ebtables options
(`IP_NF_IPTABLES_LEGACY`, `IP6_NF_IPTABLES_LEGACY`, `BRIDGE_NF_EBTABLES_LEGACY`,
`NETFILTER_XTABLES_LEGACY`) and the `NF_*_OVS` options do not exist in 6.1.

## Kconfig test

The fragment's options were applied to the preloop3 `.config` and `make olddefconfig` was
run on the 6.1.175 tree. All 210 requested options are honoured. Kconfig also enabled these
options, which the fragment does not list:

- `CRYPTO_SIMD`: selected by the x86 SIMD glue (for example `CRYPTO_AEGIS128_AESNI_SSE2`).
- `CRYPTO_SM3`: selected by `CRYPTO_SM3_GENERIC`.
- `NETPOLL` and `NET_POLL_CONTROLLER`: `def_bool NETCONSOLE`, so they follow netconsole.
- `PNFS_FLEXFILE_LAYOUT`: `default NFS_V4` with `depends on NFS_V4_1 && NFS_V3`, so it is on once `NFS_V3` is (Azure: `=m`).
- `XZ_DEC_MICROLZMA`: selected by `EROFS_FS_ZIP_LZMA`.

Some options went to `=n` only because a debug or default knob changed (for example
`UFS_DEBUG`, `NTFS_RW`, `FS_VERITY_BUILTIN_SIGNATURES`) or because a TCP congestion control
became a choice member. The default TCP congestion control is unchanged.

`CRYPTO_KDF800108_CTR` is not in the fragment. It has no prompt and no default, so only
`KEY_DH_OPERATIONS` (keyring code, outside the approved areas) can select it.

## Candidates

Columns: the option, its area, its value in the runner config (Azure), its value in preloop3
(`n` = listed as not set, `unset` = no line in the .config), whether it exists in the 6.1.175
Kconfig tree and where, whether preloop4 sets it to `=y`, and the reason.

| Option | Area | Azure | preloop3 | In 6.1 | Set `=y` | Reason |
|---|---|---|---|---|---|---|
| `CONFIG_9P_FS_POSIX_ACL` | Filesystems | `y` | n | yes (`fs/9p/Kconfig`) | yes | 9p POSIX ACL support; 9P_FS already built in; Azure =y. |
| `CONFIG_9P_FS_SECURITY` | Filesystems | `y` | n | yes (`fs/9p/Kconfig`) | yes | 9p security xattr support; Azure =y. |
| `CONFIG_ADFS_FS` | Filesystems | `m` | n | yes (`fs/adfs/Kconfig`) | yes | Read-only Acorn ADFS; Azure =m. Parity only. |
| `CONFIG_AFFS_FS` | Filesystems | `m` | n | yes (`fs/affs/Kconfig`) | yes | Read/write Amiga FFS; Azure =m, so `mount -t affs` has no module to load here. |
| `CONFIG_BEFS_FS` | Filesystems | `m` | n | yes (`fs/befs/Kconfig`) | yes | Read-only BeFS; Azure =m. Parity only. |
| `CONFIG_BFS_FS` | Filesystems | `m` | n | yes (`fs/bfs/Kconfig`) | yes | Read/write SCO BFS; Azure =m. |
| `CONFIG_CIFS_DFS_UPCALL` | Filesystems | `y` | n | yes (`fs/smb/client/Kconfig`) | yes | SMB client DFS referral upcall; Azure =y. |
| `CONFIG_CIFS_POSIX` | Filesystems | `y` | unset | yes (`fs/smb/client/Kconfig`) | yes | SMB POSIX extensions; Azure =y. |
| `CONFIG_CIFS_SWN_UPCALL` | Filesystems | `y` | n | yes (`fs/smb/client/Kconfig`) | yes | SMB client witness upcall; Azure =y. |
| `CONFIG_CIFS_UPCALL` | Filesystems | `y` | n | yes (`fs/smb/client/Kconfig`) | yes | SMB client Kerberos key upcall; Azure =y. |
| `CONFIG_CIFS_XATTR` | Filesystems | `y` | n | yes (`fs/smb/client/Kconfig`) | yes | SMB client extended attributes; CIFS already built in; Azure =y. |
| `CONFIG_CRAMFS` | Filesystems | `m` | n | yes (`fs/cramfs/Kconfig`) | yes | Compressed read-only cramfs; Azure =m. Image format produced by mkcramfs. |
| `CONFIG_CRAMFS_BLOCKDEV` | Filesystems | `y` | unset | yes (`fs/cramfs/Kconfig`) | yes | cramfs block-device backend; Azure =y. |
| `CONFIG_ECRYPT_FS` | Filesystems | `y` | n | yes (`fs/ecryptfs/Kconfig`) | yes | eCryptfs stacked encryption; Azure =y (Ubuntu default). Registers `ecryptfs`. |
| `CONFIG_ECRYPT_FS_MESSAGING` | Filesystems | `y` | unset | yes (`fs/ecryptfs/Kconfig`) | yes | eCryptfs userspace messaging; Azure =y. |
| `CONFIG_EFS_FS` | Filesystems | `m` | n | yes (`fs/efs/Kconfig`) | yes | Read-only SGI EFS; Azure =m. Parity only. |
| `CONFIG_EROFS_FS_ZIP_LZMA` | Filesystems | `y` | n | yes (`fs/erofs/Kconfig`) | yes | EROFS LZMA-compressed inodes; EROFS_FS already built in; Azure =y. |
| `CONFIG_F2FS_FS_COMPRESSION` | Filesystems | `y` | n | yes (`fs/f2fs/Kconfig`) | yes | f2fs compression; F2FS_FS already built in; Azure =y. |
| `CONFIG_F2FS_FS_LZ4` | Filesystems | `y` | unset | yes (`fs/f2fs/Kconfig`) | yes | f2fs LZ4 compression algorithm; Azure =y. |
| `CONFIG_F2FS_FS_LZ4HC` | Filesystems | `y` | unset | yes (`fs/f2fs/Kconfig`) | yes | f2fs LZ4HC compression algorithm; Azure =y. |
| `CONFIG_F2FS_FS_LZO` | Filesystems | `y` | unset | yes (`fs/f2fs/Kconfig`) | yes | f2fs LZO compression algorithm; Azure =y. |
| `CONFIG_F2FS_FS_LZORLE` | Filesystems | `y` | unset | yes (`fs/f2fs/Kconfig`) | yes | f2fs LZO-RLE compression algorithm; Azure =y. |
| `CONFIG_F2FS_FS_SECURITY` | Filesystems | `y` | n | yes (`fs/f2fs/Kconfig`) | yes | f2fs security xattrs; Azure =y. |
| `CONFIG_F2FS_FS_ZSTD` | Filesystems | `y` | unset | yes (`fs/f2fs/Kconfig`) | yes | f2fs zstd compression algorithm; Azure =y. |
| `CONFIG_FS_VERITY` | Filesystems | `y` | n | yes (`fs/verity/Kconfig`) | yes | fs-verity file authenticity; Azure =y. |
| `CONFIG_HPFS_FS` | Filesystems | `m` | n | yes (`fs/hpfs/Kconfig`) | yes | Read-only OS/2 HPFS; Azure =m. Parity only. |
| `CONFIG_JFS_POSIX_ACL` | Filesystems | `y` | n | yes (`fs/jfs/Kconfig`) | yes | JFS POSIX ACLs; JFS_FS already built in; Azure =y. |
| `CONFIG_JFS_SECURITY` | Filesystems | `y` | n | yes (`fs/jfs/Kconfig`) | yes | JFS security xattrs; Azure =y. |
| `CONFIG_JFS_STATISTICS` | Filesystems | `y` | n | yes (`fs/jfs/Kconfig`) | yes | JFS statistics in procfs; Azure =y. |
| `CONFIG_JOLIET` | Filesystems | `y` | n | yes (`fs/isofs/Kconfig`) | yes | ISO9660 Joliet extensions; ISO9660_FS already built in; Azure =y. |
| `CONFIG_NFS_ACL_SUPPORT` | Filesystems | `m` | unset | yes (`fs/Kconfig`) | yes | Shared NFS ACL support (selected when NFS_V3_ACL is on); Azure =m. |
| `CONFIG_NFS_V2` | Filesystems | `m` | n | yes (`fs/nfs/Kconfig`) | yes | NFSv2 client option; NFS_FS already built in; Azure =m. |
| `CONFIG_NFS_V3` | Filesystems | `m` | n | yes (`fs/nfs/Kconfig`) | yes | NFSv3 client option; NFS_FS already built in; Azure =m. Needed for `mount -o vers=3`. |
| `CONFIG_NFS_V3_ACL` | Filesystems | `y` | unset | yes (`fs/nfs/Kconfig`) | yes | NFSv3 ACL support; Azure =y. |
| `CONFIG_NLS_CODEPAGE_1250` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_1251` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_737` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_775` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_850` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_852` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_855` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_857` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_860` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_861` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_862` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_863` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_864` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_865` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_866` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_869` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_874` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_932` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_936` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_949` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_CODEPAGE_950` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_ISO8859_13` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_ISO8859_14` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_ISO8859_15` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_ISO8859_2` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_ISO8859_3` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_ISO8859_4` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_ISO8859_5` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_ISO8859_6` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_ISO8859_7` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_ISO8859_8` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_ISO8859_9` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_KOI8_R` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_KOI8_U` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_MAC_CELTIC` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_MAC_CENTEURO` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_MAC_CROATIAN` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_MAC_CYRILLIC` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_MAC_GAELIC` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_MAC_GREEK` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_MAC_ICELAND` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_MAC_INUIT` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_MAC_ROMAN` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_MAC_ROMANIAN` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NLS_MAC_TURKISH` | Filesystems | `m` | n | yes (`fs/nls/Kconfig`) | yes | Charset/codepage table loaded by vfat/hfs/isofs/ntfs mounts (iocharset=/codepage=). Azure =m. |
| `CONFIG_NTFS3_FS_POSIX_ACL` | Filesystems | `y` | n | yes (`fs/ntfs3/Kconfig`) | yes | ntfs3 POSIX ACLs; NTFS3_FS already built in; Azure =y. |
| `CONFIG_NTFS3_LZX_XPRESS` | Filesystems | `y` | n | yes (`fs/ntfs3/Kconfig`) | yes | ntfs3 LZX/XPRESS decompression for compressed files; Azure =y. |
| `CONFIG_NTFS_FS` | Filesystems | `m` | n | yes (`fs/ntfs/Kconfig`) | yes | Read-only legacy NTFS driver (registers `ntfs`); Azure =m. ntfs3 (already built in) is the read/write driver. |
| `CONFIG_OMFS_FS` | Filesystems | `m` | n | yes (`fs/omfs/Kconfig`) | yes | Read/write SGI OMFS; Azure =m. |
| `CONFIG_QFMT_V1` | Filesystems | `m` | n | yes (`fs/quota/Kconfig`) | yes | Quota file format v1; QUOTA already built in; Azure =m. |
| `CONFIG_QFMT_V2` | Filesystems | `m` | n | yes (`fs/quota/Kconfig`) | yes | Quota file format v2; QUOTA already built in; Azure =m. |
| `CONFIG_QNX4FS_FS` | Filesystems | `m` | n | yes (`fs/qnx4/Kconfig`) | yes | Read/write QNX4 filesystem; Azure =m. |
| `CONFIG_QNX6FS_FS` | Filesystems | `m` | n | yes (`fs/qnx6/Kconfig`) | yes | Read/write QNX6 filesystem; Azure =m. |
| `CONFIG_QUOTA_TREE` | Filesystems | `m` | unset | yes (`fs/quota/Kconfig`) | yes | Quota tree format; Azure =m. |
| `CONFIG_ROMFS_BACKED_BY_BLOCK` | Filesystems | `y` | unset | yes (`fs/romfs/Kconfig`) | yes | romfs on block devices; Azure =y. |
| `CONFIG_ROMFS_FS` | Filesystems | `m` | n | yes (`fs/romfs/Kconfig`) | yes | romfs read-only image filesystem; Azure =m. |
| `CONFIG_ROMFS_ON_BLOCK` | Filesystems | `y` | unset | yes (`fs/romfs/Kconfig`) | yes | romfs on block devices; Azure =y. |
| `CONFIG_UFS_FS` | Filesystems | `m` | n | yes (`fs/ufs/Kconfig`) | yes | UFS, read-only here (UFS_FS_WRITE stays off); Azure =m. Parity only. |
| `CONFIG_UNICODE` | Filesystems | `y` | n | yes (`fs/unicode/Kconfig`) | yes | UTF-8 normalization and casefold tables for casefolded directories; Azure =m. |
| `CONFIG_VXFS_FS` | Filesystems | `m` | n | yes (`fs/freevxfs/Kconfig`) | yes | Read-only Veritas VxFS (freevxfs, registers `vxfs`); Azure =m. Parity only. |
| `CONFIG_ZISOFS` | Filesystems | `y` | n | yes (`fs/isofs/Kconfig`) | yes | ISO9660 zisofs decompression; Azure =y. |
| `CONFIG_9P_FSCACHE` | Filesystems | `y` | n | yes (`fs/9p/Kconfig`) | no | FS-Cache for 9p; cache infrastructure is not part of parity. |
| `CONFIG_AFS_FS` | Filesystems | `m` | n | yes (`fs/afs/Kconfig`) | no | AFS client needs an AFS cell; no CI use. |
| `CONFIG_AFS_FSCACHE` | Filesystems | `y` | unset | yes (`fs/afs/Kconfig`) | no | FS-Cache for AFS; cache infrastructure is not part of parity. |
| `CONFIG_ARCH_SUPPORTS_HUGETLBFS` | Filesystems | `y` | unset | yes (`fs/Kconfig`) | no | Architecture capability flag, not a user option. |
| `CONFIG_CACHEFILES` | Filesystems | `m` | n | yes (`fs/cachefiles/Kconfig`) | no | FS-Cache backend; cache infrastructure is not part of parity. |
| `CONFIG_CACHEFILES_ONDEMAND` | Filesystems | `y` | unset | yes (`fs/cachefiles/Kconfig`) | no | FS-Cache backend option; CACHEFILES not taken. |
| `CONFIG_CEPH_FS` | Filesystems | `m` | n | yes (`fs/ceph/Kconfig`) | no | Ceph client needs a Ceph cluster; no CI use. |
| `CONFIG_CEPH_FSCACHE` | Filesystems | `y` | unset | yes (`fs/ceph/Kconfig`) | no | FS-Cache for Ceph; cache infrastructure is not part of parity. |
| `CONFIG_CEPH_FS_POSIX_ACL` | Filesystems | `y` | unset | yes (`fs/ceph/Kconfig`) | no | Ceph client option; CEPH_FS not taken. |
| `CONFIG_CEPH_FS_SECURITY_LABEL` | Filesystems | `y` | unset | yes (`fs/ceph/Kconfig`) | no | Ceph client option; CEPH_FS not taken. |
| `CONFIG_CIFS_FSCACHE` | Filesystems | `y` | n | yes (`fs/smb/client/Kconfig`) | no | FS-Cache for CIFS; cache infrastructure is not part of parity. |
| `CONFIG_CODA_FS` | Filesystems | `m` | n | yes (`fs/coda/Kconfig`) | no | Coda client needs a Coda server; no CI use. |
| `CONFIG_DLM` | Filesystems | `m` | n | yes (`fs/dlm/Kconfig`) | no | Distributed lock manager (cluster infrastructure). |
| `CONFIG_EFIVAR_FS` | Filesystems | `y` | unset | yes (`fs/efivarfs/Kconfig`) | no | Needs EFI firmware; Firecracker has none. |
| `CONFIG_EROFS_FS_BACKED_BY_FILE` | Filesystems | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_EROFS_FS_ONDEMAND` | Filesystems | `y` | unset | yes (`fs/erofs/Kconfig`) | no | Needs CACHEFILES_ONDEMAND; not taken. |
| `CONFIG_EROFS_FS_PCPU_KTHREAD` | Filesystems | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_EROFS_FS_ZIP_ACCEL` | Filesystems | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_EROFS_FS_ZIP_DEFLATE` | Filesystems | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_EROFS_FS_ZIP_ZSTD` | Filesystems | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_EXPORTFS_BLOCK_OPS` | Filesystems | `y` | n | yes (`fs/Kconfig`) | no | Needed only by NFSD block layouts. |
| `CONFIG_F2FS_UNFAIR_RWSEM` | Filesystems | `y` | n | yes (`fs/f2fs/Kconfig`) | no | f2fs locking tweak tied to blk-cgroup; performance knob. |
| `CONFIG_FSCACHE_STATS` | Filesystems | `y` | n | yes (`fs/fscache/Kconfig`) | no | FS-Cache statistics in procfs; debug only. |
| `CONFIG_FS_ENCRYPTION_INLINE_CRYPT` | Filesystems | `y` | unset | yes (`fs/crypto/Kconfig`) | no | Requires blk-crypto inline hardware encryption. |
| `CONFIG_FS_STACK` | Filesystems | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_FS_VERITY_BUILTIN_SIGNATURES` | Filesystems | `y` | unset | yes (`fs/verity/Kconfig`) | no | Needs built-in fs-verity signing keys; not taken. |
| `CONFIG_GFS2_FS` | Filesystems | `m` | n | yes (`fs/gfs2/Kconfig`) | no | Cluster filesystem; needs DLM and a cluster. |
| `CONFIG_GFS2_FS_LOCKING_DLM` | Filesystems | `y` | unset | yes (`fs/gfs2/Kconfig`) | no | Cluster filesystem option; GFS2_FS not taken. |
| `CONFIG_NETFS_STATS` | Filesystems | `y` | n | yes (`fs/netfs/Kconfig`) | no | Netfs statistics in procfs; debug only. |
| `CONFIG_NFSD_BLOCKLAYOUT` | Filesystems | `y` | n | yes (`fs/nfsd/Kconfig`) | no | NFS server pNFS block layout; NFSD is built in for parity but server-side options are not. |
| `CONFIG_NFSD_FLEXFILELAYOUT` | Filesystems | `y` | n | yes (`fs/nfsd/Kconfig`) | no | NFS server pNFS flexfile layout; server-side option. |
| `CONFIG_NFSD_PNFS` | Filesystems | `y` | unset | yes (`fs/nfsd/Kconfig`) | no | NFS server pNFS support; server-side option. |
| `CONFIG_NFSD_SCSILAYOUT` | Filesystems | `y` | n | yes (`fs/nfsd/Kconfig`) | no | NFS server pNFS SCSI layout; server-side option. |
| `CONFIG_NFSD_V3_ACL` | Filesystems | `y` | n | yes (`fs/nfsd/Kconfig`) | no | NFS server v3 ACLs; server-side option. |
| `CONFIG_NFSD_V4_2_INTER_SSC` | Filesystems | `y` | n | yes (`fs/nfsd/Kconfig`) | no | NFS server inter-server copy; server-side option. |
| `CONFIG_NFSD_V4_DELEG_TIMESTAMPS` | Filesystems | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_NFSD_V4_SECURITY_LABEL` | Filesystems | `y` | n | yes (`fs/nfsd/Kconfig`) | no | NFS server security labels; server-side option. |
| `CONFIG_NFS_DEBUG` | Filesystems | `y` | unset | yes (`fs/nfs/Kconfig`) | no | NFS debug output; debug only. |
| `CONFIG_NFS_FSCACHE` | Filesystems | `y` | n | yes (`fs/nfs/Kconfig`) | no | FS-Cache for NFS; cache infrastructure is not part of parity. |
| `CONFIG_NFS_V4_1_MIGRATION` | Filesystems | `y` | n | yes (`fs/nfs/Kconfig`) | no | NFSv4.1 migration support; not needed for CI mounts. |
| `CONFIG_NLS_UCS2_UTILS` | Filesystems | `m` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_OCFS2_DEBUG_MASKLOG` | Filesystems | `y` | unset | yes (`fs/ocfs2/Kconfig`) | no | Cluster filesystem debugging; OCFS2_FS not taken. |
| `CONFIG_OCFS2_FS` | Filesystems | `m` | n | yes (`fs/ocfs2/Kconfig`) | no | Cluster filesystem; needs a cluster stack. |
| `CONFIG_OCFS2_FS_O2CB` | Filesystems | `m` | unset | yes (`fs/ocfs2/Kconfig`) | no | Cluster filesystem option; OCFS2_FS not taken. |
| `CONFIG_OCFS2_FS_STATS` | Filesystems | `y` | unset | yes (`fs/ocfs2/Kconfig`) | no | Cluster filesystem debug stats; OCFS2_FS not taken. |
| `CONFIG_OCFS2_FS_USERSPACE_CLUSTER` | Filesystems | `m` | unset | yes (`fs/ocfs2/Kconfig`) | no | Cluster filesystem option; OCFS2_FS not taken. |
| `CONFIG_PNFS_FLEXFILE_LAYOUT` | Filesystems | `m` | unset | yes (`fs/nfs/Kconfig`) | auto | Kconfig default (`default NFS_V4`, `depends on NFS_V4_1 && NFS_V3`): on once NFS_V3 is on. Azure =m. |
| `CONFIG_PROC_CPU_RESCTRL` | Filesystems | `y` | unset | yes (`fs/proc/Kconfig`) | no | resctrl needs host QoS hardware exposed to the guest. |
| `CONFIG_PROC_VMCORE` | Filesystems | `y` | unset | yes (`fs/proc/Kconfig`) | no | Crash-dump interface; kdump is out of scope. |
| `CONFIG_PROC_VMCORE_DEVICE_DUMP` | Filesystems | `y` | unset | yes (`fs/proc/Kconfig`) | no | Crash-dump interface; kdump is out of scope. |
| `CONFIG_PSTORE_BLK` | Filesystems | `m` | n | yes (`fs/pstore/Kconfig`) | no | pstore crash-log backend on a block device; no persistent device in Firecracker. |
| `CONFIG_PSTORE_RAM` | Filesystems | `m` | n | yes (`fs/pstore/Kconfig`) | no | pstore crash-log backend in persistent RAM; not present in Firecracker. |
| `CONFIG_PSTORE_ZONE` | Filesystems | `m` | unset | yes (`fs/pstore/Kconfig`) | no | pstore crash-log backend; not present in Firecracker. |
| `CONFIG_SMB_SERVER` | Filesystems | `m` | n | yes (`fs/smb/server/Kconfig`) | no | ksmbd SMB server; a runner guest is a client, not a server. |
| `CONFIG_SMB_SERVER_CHECK_CAP_NET_ADMIN` | Filesystems | `y` | unset | yes (`fs/smb/server/Kconfig`) | no | ksmbd option; SMB_SERVER not taken. |
| `CONFIG_SMB_SERVER_KERBEROS5` | Filesystems | `y` | unset | yes (`fs/smb/server/Kconfig`) | no | ksmbd option; SMB_SERVER not taken. |
| `CONFIG_SMB_SERVER_SMBDIRECT` | Filesystems | `y` | unset | yes (`fs/smb/server/Kconfig`) | no | ksmbd option; SMB_SERVER not taken. |
| `CONFIG_SQUASHFS_CHOICE_DECOMP_BY_MOUNT` | Filesystems | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_SQUASHFS_DECOMP_MULTI` | Filesystems | `y` | n | yes (`fs/squashfs/Kconfig`) | no | squashfs decompressor threading knob; SQUASHFS already built in. |
| `CONFIG_SQUASHFS_DECOMP_MULTI_PERCPU` | Filesystems | `y` | n | yes (`fs/squashfs/Kconfig`) | no | squashfs decompressor threading knob; SQUASHFS already built in. |
| `CONFIG_SQUASHFS_FILE_DIRECT` | Filesystems | `y` | n | yes (`fs/squashfs/Kconfig`) | no | squashfs direct-I/O performance knob; SQUASHFS already built in. |
| `CONFIG_SQUASHFS_MOUNT_DECOMP_THREADS` | Filesystems | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_TMPFS_INODE64` | Filesystems | `y` | n | yes (`fs/Kconfig`) | no | tmpfs inode-number behaviour switch; a behaviour change, not parity. |
| `CONFIG_CRYPTO_AEGIS128` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_AEGIS128_AESNI_SSE2` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | AES-NI accelerated AEGIS-128. Azure =m. |
| `CONFIG_CRYPTO_AES_NI_INTEL` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | AES-NI accelerated AES cipher/AEAD glue for x86_64. Azure =m. |
| `CONFIG_CRYPTO_ANSI_CPRNG` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | ANSI X9.31 PRNG. Azure =m. |
| `CONFIG_CRYPTO_ARIA` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_ARIA_AESNI_AVX_X86_64` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_BLOWFISH` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_BLOWFISH_COMMON` | Crypto | `m` | unset | yes (`crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_BLOWFISH_X86_64` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_CAMELLIA` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_CAMELLIA_AESNI_AVX2_X86_64` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_CAMELLIA_AESNI_AVX_X86_64` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_CAMELLIA_X86_64` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_CAST5` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_CAST5_AVX_X86_64` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_CAST6` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_CAST6_AVX_X86_64` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_CAST_COMMON` | Crypto | `m` | unset | yes (`crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_DES3_EDE_X86_64` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_DH_RFC7919_GROUPS` | Crypto | `y` | n | yes (`crypto/Kconfig`) | yes | RFC 7919 FFDHE groups for the DH KPP. Azure =y. |
| `CONFIG_CRYPTO_ECHAINIV` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | IV generator that net/xfrm/xfrm_algo.c selects for the cbc(des), cbc(des3_ede) and cbc(cast5) IPsec transforms. Azure =m. |
| `CONFIG_CRYPTO_ECRDSA` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | GOST R 34.10-2012 signatures (software). Azure =m. |
| `CONFIG_CRYPTO_FCRYPT` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | fcrypt cipher (legacy RxRPC/AFS). Azure =m. |
| `CONFIG_CRYPTO_GHASH_CLMUL_NI_INTEL` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | PCLMULQDQ accelerated GHASH for gcm(aes). Azure =m. |
| `CONFIG_CRYPTO_HCTR2` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | HCTR2 wide-block mode. Azure =m. |
| `CONFIG_CRYPTO_MICHAEL_MIC` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | Michael MIC (TKIP). Azure =m. |
| `CONFIG_CRYPTO_NHPOLY1305_AVX2` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | AVX2 accelerated NHPoly1305 (adiantum support). Azure =m. |
| `CONFIG_CRYPTO_NHPOLY1305_SSE2` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | SSE2 accelerated NHPoly1305 (adiantum support). Azure =m. |
| `CONFIG_CRYPTO_PCBC` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | PCBC mode. Azure =m. |
| `CONFIG_CRYPTO_PCRYPT` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | Parallel AEAD wrapper; needs SMP. Azure =m. |
| `CONFIG_CRYPTO_POLYVAL` | Crypto | `m` | unset | yes (`crypto/Kconfig`) | yes | POLYVAL universal hash (selected by HCTR2). Azure =m. |
| `CONFIG_CRYPTO_POLYVAL_CLMUL_NI` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | PCLMULQDQ accelerated POLYVAL. Azure =m. |
| `CONFIG_CRYPTO_RMD160` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | RIPEMD-160 hash. Azure =m. |
| `CONFIG_CRYPTO_SERPENT` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_SERPENT_AVX2_X86_64` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_SERPENT_AVX_X86_64` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_SERPENT_SSE2_X86_64` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_SM3_AVX_X86_64` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | AVX SM3 hash glue. Azure =m. |
| `CONFIG_CRYPTO_SM3_GENERIC` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | SM3 hash (software). Azure =m. |
| `CONFIG_CRYPTO_SM4` | Crypto | `m` | unset | yes (`crypto/Kconfig`) | yes | SM4 cipher library. Azure =m. |
| `CONFIG_CRYPTO_SM4_AESNI_AVX2_X86_64` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | AES-NI/AVX2 SM4 glue. Azure =m. |
| `CONFIG_CRYPTO_SM4_AESNI_AVX_X86_64` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | AES-NI/AVX SM4 glue. Azure =m. |
| `CONFIG_CRYPTO_SM4_GENERIC` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | SM4 cipher (software). Azure =m. |
| `CONFIG_CRYPTO_STREEBOG` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | GOST Streebog hash (software). Azure =m. |
| `CONFIG_CRYPTO_TWOFISH` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_TWOFISH_AVX_X86_64` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_TWOFISH_COMMON` | Crypto | `m` | unset | yes (`crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_TWOFISH_X86_64` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_TWOFISH_X86_64_3WAY` | Crypto | `m` | n | yes (`arch/x86/crypto/Kconfig`) | yes | Software crypto algorithm or x86 glue that Azure builds as a module; parity with the runner's loadable set. |
| `CONFIG_CRYPTO_USER` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | Netlink crypto configuration interface (crconf). Azure =m. |
| `CONFIG_CRYPTO_WP512` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | Whirlpool-512 hash (software). Azure =m. |
| `CONFIG_CRYPTO_XCBC` | Crypto | `m` | n | yes (`crypto/Kconfig`) | yes | AES-XCBC-MAC authenticator; net/xfrm/xfrm_algo.c uses xcbc(aes) for IPsec authentication. Azure =m. |
| `CONFIG_CRYPTO_XCTR` | Crypto | `m` | unset | yes (`crypto/Kconfig`) | yes | XCTR mode (used by HCTR2). Azure =m. |
| `CONFIG_CRYPTO_ARIA_AESNI_AVX2_X86_64` | Crypto | `m` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_CRYPTO_ARIA_GFNI_AVX512_X86_64` | Crypto | `m` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_CRYPTO_ENGINE` | Crypto | `m` | unset | yes (`crypto/Kconfig`) | no | Framework used only by hardware crypto-accelerator drivers. |
| `CONFIG_CRYPTO_GENIV` | Crypto | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_CRYPTO_HKDF` | Crypto | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_CRYPTO_KDF800108_CTR` | Crypto | `y` | unset | yes (`crypto/Kconfig`) | no | Not settable: no prompt and no default; only KEY_DH_OPERATIONS (keyring, outside scope) selects it. |
| `CONFIG_CRYPTO_KRB5` | Crypto | `m` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_CRYPTO_KRB5ENC` | Crypto | `m` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_CRYPTO_KRB5_SELFTESTS` | Crypto | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_CRYPTO_LIB_AESGCM` | Crypto | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_CRYPTO_LIB_CURVE25519_INTERNAL` | Crypto | `m` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_CRYPTO_LIB_GF128MUL` | Crypto | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_CRYPTO_LIB_SHA1_ARCH` | Crypto | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_CRYPTO_LIB_SHA256_ARCH` | Crypto | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_CRYPTO_LIB_SHA512` | Crypto | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_CRYPTO_LIB_SHA512_ARCH` | Crypto | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_CRYPTO_LIB_SM3` | Crypto | `m` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_CRYPTO_SIG` | Crypto | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_CRYPTO_SIG2` | Crypto | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_SIGNED_PE_FILE_VERIFICATION` | Crypto | `y` | n | yes (`crypto/asymmetric_keys/Kconfig`) | no | PE/EFI image signature verification; no EFI boot in Firecracker. |
| `CONFIG_INET6_AH` | IPsec | `m` | n | yes (`net/ipv6/Kconfig`) | yes | IPv6 Authentication Header (ah6). Azure =m. |
| `CONFIG_INET6_ESP` | IPsec | `m` | n | yes (`net/ipv6/Kconfig`) | yes | IPv6 ESP (esp6). Azure =m. |
| `CONFIG_INET6_ESPINTCP` | IPsec | `y` | unset | yes (`net/ipv6/Kconfig`) | yes | ESP over TCP encapsulation for IPv6. Azure =y. |
| `CONFIG_INET6_ESP_OFFLOAD` | IPsec | `m` | unset | yes (`net/ipv6/Kconfig`) | yes | ESP GSO/GRO handlers for IPv6 (esp6_offload). Azure =m. |
| `CONFIG_INET_AH` | IPsec | `m` | n | yes (`net/ipv4/Kconfig`) | yes | IPv4 Authentication Header (ah4). Azure =m. |
| `CONFIG_INET_ESP` | IPsec | `m` | n | yes (`net/ipv4/Kconfig`) | yes | IPv4 ESP (esp4). Azure =m. |
| `CONFIG_INET_ESPINTCP` | IPsec | `y` | unset | yes (`net/ipv4/Kconfig`) | yes | ESP over TCP encapsulation (RFC 8229). Azure =y. |
| `CONFIG_INET_ESP_OFFLOAD` | IPsec | `m` | unset | yes (`net/ipv4/Kconfig`) | yes | ESP GSO/GRO handlers for IPv4 (esp4_offload). Azure =m. |
| `CONFIG_INET_IPCOMP` | IPsec | `m` | n | yes (`net/ipv4/Kconfig`) | yes | IPv4 IPComp (ipcomp). Azure =m. |
| `CONFIG_INET_XFRM_TUNNEL` | IPsec | `m` | unset | yes (`net/ipv4/Kconfig`) | yes | IPv4 xfrm tunnel mode (ipip-style). Azure =m. |
| `CONFIG_NET_KEY` | IPsec | `m` | n | yes (`net/xfrm/Kconfig`) | yes | PF_KEYv2 socket API (af_key) for IPsec key management tools. Azure =m. |
| `CONFIG_XFRM_AH` | IPsec | `m` | unset | yes (`net/xfrm/Kconfig`) | yes | xfrm AH transform (no prompt; selected by INET_AH and INET6_AH). Azure =m. |
| `CONFIG_XFRM_ESP` | IPsec | `m` | unset | yes (`net/xfrm/Kconfig`) | yes | xfrm ESP transform (no prompt; selected by INET_ESP and INET6_ESP). Azure =m. |
| `CONFIG_XFRM_ESPINTCP` | IPsec | `y` | unset | yes (`net/xfrm/Kconfig`) | yes | xfrm ESP-in-TCP support. Azure =y. |
| `CONFIG_XFRM_INTERFACE` | IPsec | `m` | n | yes (`net/xfrm/Kconfig`) | yes | xfrm virtual interfaces (route-based IPsec). Azure =m. |
| `CONFIG_XFRM_OFFLOAD` | IPsec | `y` | unset | yes (`net/xfrm/Kconfig`) | yes | xfrm offload support (no prompt; selected by the ESP offload options). Azure =y. |
| `CONFIG_XFRM_IPTFS` | IPsec | `m` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_XFRM_USER_COMPAT` | IPsec | `m` | n | yes (`net/xfrm/Kconfig`) | no | 32-bit compat for the xfrm netlink API; no 32-bit userspace in scope. |
| `CONFIG_BAREUDP` | Networking and netfilter | `m` | n | yes (`drivers/net/Kconfig`) | yes | bareudp tunnel device (requested tunnel family). Azure =m. |
| `CONFIG_CAN_VCAN` | Networking and netfilter | `m` | n | yes (`drivers/net/can/Kconfig`) | yes | Virtual CAN interface (CAN core already built in). Azure =m. |
| `CONFIG_CAN_VXCAN` | Networking and netfilter | `m` | n | yes (`drivers/net/can/Kconfig`) | yes | Virtual CAN tunnel pairs (CAN core already built in). Azure =m. |
| `CONFIG_CLS_U32_MARK` | Networking and netfilter | `y` | n | yes (`net/sched/Kconfig`) | yes | u32 classifier netfilter-mark key. Azure =y. |
| `CONFIG_GACT_PROB` | Networking and netfilter | `y` | n | yes (`net/sched/Kconfig`) | yes | gact action probability option. Azure =y. |
| `CONFIG_INET_RAW_DIAG` | Networking and netfilter | `m` | n | yes (`net/ipv4/Kconfig`) | yes | sock_diag for raw IP sockets (ss -w). INET_DIAG is already built in. Azure =m. |
| `CONFIG_INET_SCTP_DIAG` | Networking and netfilter | `m` | unset | yes (`net/sctp/Kconfig`) | yes | sock_diag for SCTP sockets (used by ss). Azure =m. |
| `CONFIG_INET_UDP_DIAG` | Networking and netfilter | `m` | n | yes (`net/ipv4/Kconfig`) | yes | sock_diag for UDP sockets (ss -u). INET_DIAG is already built in. Azure =m. |
| `CONFIG_IPV6_FOU_TUNNEL` | Networking and netfilter | `m` | unset | yes (`net/ipv6/Kconfig`) | yes | Foo-over-UDP over IPv6 tunnels. Azure =m. |
| `CONFIG_IPV6_SIT_6RD` | Networking and netfilter | `y` | n | yes (`net/ipv6/Kconfig`) | yes | 6rd support on SIT tunnels. Azure =y. |
| `CONFIG_IP_SCTP` | Networking and netfilter | `m` | n | yes (`net/sctp/Kconfig`) | yes | SCTP protocol (sctp.ko). Azure =m. |
| `CONFIG_L2TP` | Networking and netfilter | `m` | n | yes (`net/l2tp/Kconfig`) | yes | L2TP tunnels (requested tunnel family). Azure =m. |
| `CONFIG_L2TP_DEBUGFS` | Networking and netfilter | `m` | unset | yes (`net/l2tp/Kconfig`) | yes | L2TP debugfs files. Azure =m. |
| `CONFIG_L2TP_ETH` | Networking and netfilter | `m` | unset | yes (`net/l2tp/Kconfig`) | yes | L2TP Ethernet pseudowires. Azure =m. |
| `CONFIG_L2TP_IP` | Networking and netfilter | `m` | unset | yes (`net/l2tp/Kconfig`) | yes | L2TP over IP. Azure =m. |
| `CONFIG_L2TP_V3` | Networking and netfilter | `y` | unset | yes (`net/l2tp/Kconfig`) | yes | L2TPv3 tunnels. Azure =y. |
| `CONFIG_MACSEC` | Networking and netfilter | `m` | n | yes (`drivers/net/Kconfig`) | yes | IEEE 802.1AE MACsec netdevice (crypto API). Azure =m. |
| `CONFIG_MPLS_IPTUNNEL` | Networking and netfilter | `m` | unset | yes (`net/mpls/Kconfig`) | yes | IP-in-MPLS encapsulation (ip encap mpls). Azure =m. |
| `CONFIG_MPLS_ROUTING` | Networking and netfilter | `m` | n | yes (`net/mpls/Kconfig`) | yes | MPLS forwarding (MPLS core is already built in). Azure =m. |
| `CONFIG_NETCONSOLE` | Networking and netfilter | `m` | n | yes (`drivers/net/Kconfig`) | yes | netconsole: kernel log over UDP. Azure =m. |
| `CONFIG_NETCONSOLE_DYNAMIC` | Networking and netfilter | `y` | unset | yes (`drivers/net/Kconfig`) | yes | netconsole dynamic target reconfiguration. Azure =y. |
| `CONFIG_NET_DROP_MONITOR` | Networking and netfilter | `y` | n | yes (`net/Kconfig`) | yes | Drop monitor netlink family (dropwatch). Azure =y. |
| `CONFIG_NET_FOU_IP_TUNNELS` | Networking and netfilter | `y` | n | yes (`net/ipv4/Kconfig`) | yes | FOU tunnel support for IP tunnel devices. Azure =y. |
| `CONFIG_NET_IPGRE_BROADCAST` | Networking and netfilter | `y` | n | yes (`net/ipv4/Kconfig`) | yes | GRE broadcast/multicast support (NET_IPGRE is already built in). Azure =y. |
| `CONFIG_NET_MPLS_GSO` | Networking and netfilter | `m` | n | yes (`net/mpls/Kconfig`) | yes | MPLS GSO support. Azure =m. |
| `CONFIG_NET_PKTGEN` | Networking and netfilter | `m` | n | yes (`net/Kconfig`) | yes | pktgen packet generator for network tests. Azure =m. |
| `CONFIG_NET_TC_SKB_EXT` | Networking and netfilter | `y` | n | yes (`net/sched/Kconfig`) | yes | tc recirculation skb extension (used when tc actions recirculate packets). Azure =y. |
| `CONFIG_NET_VRF` | Networking and netfilter | `m` | n | yes (`drivers/net/Kconfig`) | yes | VRF devices. Azure =m. |
| `CONFIG_NLMON` | Networking and netfilter | `m` | n | yes (`drivers/net/Kconfig`) | yes | Netlink monitor device for capturing netlink traffic. Azure =m. |
| `CONFIG_SCTP_COOKIE_HMAC_MD5` | Networking and netfilter | `y` | unset | yes (`net/sctp/Kconfig`) | yes | SCTP cookie HMAC-MD5 option. Azure =y. |
| `CONFIG_SCTP_COOKIE_HMAC_SHA1` | Networking and netfilter | `y` | unset | yes (`net/sctp/Kconfig`) | yes | SCTP cookie HMAC-SHA1 option. Azure =y. |
| `CONFIG_SCTP_DEFAULT_COOKIE_HMAC_SHA1` | Networking and netfilter | `y` | unset | yes (`net/sctp/Kconfig`) | yes | SCTP default cookie HMAC-SHA1. Azure =y. |
| `CONFIG_TCP_CONG_BIC` | Networking and netfilter | `m` | n | yes (`net/ipv4/Kconfig`) | yes | TCP congestion control bic; listed in tcp_available_congestion_control when built in. Azure =m. |
| `CONFIG_TCP_CONG_CDG` | Networking and netfilter | `m` | n | yes (`net/ipv4/Kconfig`) | yes | TCP congestion control cdg; listed in tcp_available_congestion_control when built in. Azure =m. |
| `CONFIG_TCP_CONG_DCTCP` | Networking and netfilter | `m` | n | yes (`net/ipv4/Kconfig`) | yes | TCP congestion control dctcp; listed in tcp_available_congestion_control when built in. Azure =m. |
| `CONFIG_TCP_CONG_HSTCP` | Networking and netfilter | `m` | n | yes (`net/ipv4/Kconfig`) | yes | TCP congestion control hstcp; listed in tcp_available_congestion_control when built in. Azure =m. |
| `CONFIG_TCP_CONG_HTCP` | Networking and netfilter | `m` | n | yes (`net/ipv4/Kconfig`) | yes | TCP congestion control htcp; listed in tcp_available_congestion_control when built in. Azure =m. |
| `CONFIG_TCP_CONG_HYBLA` | Networking and netfilter | `m` | n | yes (`net/ipv4/Kconfig`) | yes | TCP congestion control hybla; listed in tcp_available_congestion_control when built in. Azure =m. |
| `CONFIG_TCP_CONG_ILLINOIS` | Networking and netfilter | `m` | n | yes (`net/ipv4/Kconfig`) | yes | TCP congestion control illinois; listed in tcp_available_congestion_control when built in. Azure =m. |
| `CONFIG_TCP_CONG_LP` | Networking and netfilter | `m` | n | yes (`net/ipv4/Kconfig`) | yes | TCP congestion control lp; listed in tcp_available_congestion_control when built in. Azure =m. |
| `CONFIG_TCP_CONG_NV` | Networking and netfilter | `m` | n | yes (`net/ipv4/Kconfig`) | yes | TCP congestion control nv; listed in tcp_available_congestion_control when built in. Azure =m. |
| `CONFIG_TCP_CONG_SCALABLE` | Networking and netfilter | `m` | n | yes (`net/ipv4/Kconfig`) | yes | TCP congestion control scalable; listed in tcp_available_congestion_control when built in. Azure =m. |
| `CONFIG_TCP_CONG_VEGAS` | Networking and netfilter | `m` | n | yes (`net/ipv4/Kconfig`) | yes | TCP congestion control vegas; listed in tcp_available_congestion_control when built in. Azure =m. |
| `CONFIG_TCP_CONG_VENO` | Networking and netfilter | `m` | n | yes (`net/ipv4/Kconfig`) | yes | TCP congestion control veno; listed in tcp_available_congestion_control when built in. Azure =m. |
| `CONFIG_TCP_CONG_WESTWOOD` | Networking and netfilter | `m` | n | yes (`net/ipv4/Kconfig`) | yes | TCP congestion control westwood; listed in tcp_available_congestion_control when built in. Azure =m. |
| `CONFIG_TCP_CONG_YEAH` | Networking and netfilter | `m` | n | yes (`net/ipv4/Kconfig`) | yes | TCP congestion control yeah; listed in tcp_available_congestion_control when built in. Azure =m. |
| `CONFIG_6LOWPAN` | Networking and netfilter | `m` | n | yes (`net/6lowpan/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_6LOWPAN_NHC` | Networking and netfilter | `m` | unset | yes (`net/6lowpan/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_6LOWPAN_NHC_DEST` | Networking and netfilter | `m` | unset | yes (`net/6lowpan/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_6LOWPAN_NHC_FRAGMENT` | Networking and netfilter | `m` | unset | yes (`net/6lowpan/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_6LOWPAN_NHC_HOP` | Networking and netfilter | `m` | unset | yes (`net/6lowpan/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_6LOWPAN_NHC_IPV6` | Networking and netfilter | `m` | unset | yes (`net/6lowpan/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_6LOWPAN_NHC_MOBILITY` | Networking and netfilter | `m` | unset | yes (`net/6lowpan/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_6LOWPAN_NHC_ROUTING` | Networking and netfilter | `m` | unset | yes (`net/6lowpan/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_6LOWPAN_NHC_UDP` | Networking and netfilter | `m` | unset | yes (`net/6lowpan/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_AF_KCM` | Networking and netfilter | `m` | n | yes (`net/kcm/Kconfig`) | no | Cluster, RDMA or legacy protocol family; no CI use. |
| `CONFIG_AF_RXRPC` | Networking and netfilter | `m` | n | yes (`net/rxrpc/Kconfig`) | no | Cluster, RDMA or legacy protocol family; no CI use. |
| `CONFIG_AF_RXRPC_IPV6` | Networking and netfilter | `y` | unset | yes (`net/rxrpc/Kconfig`) | no | Cluster, RDMA or legacy protocol family; no CI use. |
| `CONFIG_ATM` | Networking and netfilter | `m` | n | yes (`net/atm/Kconfig`) | no | Legacy WAN/radio protocol family; no use in a guest. |
| `CONFIG_ATM_BR2684` | Networking and netfilter | `m` | unset | yes (`net/atm/Kconfig`) | no | Legacy WAN/radio protocol family; no use in a guest. |
| `CONFIG_ATM_CLIP` | Networking and netfilter | `m` | unset | yes (`net/atm/Kconfig`) | no | Legacy WAN/radio protocol family; no use in a guest. |
| `CONFIG_ATM_LANE` | Networking and netfilter | `m` | unset | yes (`net/atm/Kconfig`) | no | Legacy WAN/radio protocol family; no use in a guest. |
| `CONFIG_ATM_MPOA` | Networking and netfilter | `m` | unset | yes (`net/atm/Kconfig`) | no | Legacy WAN/radio protocol family; no use in a guest. |
| `CONFIG_AX25` | Networking and netfilter | `m` | unset | yes (`net/ax25/Kconfig`) | no | Legacy WAN/radio protocol family; no use in a guest. |
| `CONFIG_AX25_DAMA_SLAVE` | Networking and netfilter | `y` | unset | yes (`net/ax25/Kconfig`) | no | Legacy WAN/radio protocol family; no use in a guest. |
| `CONFIG_BATMAN_ADV` | Networking and netfilter | `m` | n | yes (`net/batman-adv/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_BATMAN_ADV_BLA` | Networking and netfilter | `y` | unset | yes (`net/batman-adv/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_BATMAN_ADV_DAT` | Networking and netfilter | `y` | unset | yes (`net/batman-adv/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_BATMAN_ADV_MCAST` | Networking and netfilter | `y` | unset | yes (`net/batman-adv/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_BATMAN_ADV_NC` | Networking and netfilter | `y` | unset | yes (`net/batman-adv/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_BRIDGE_NF_EBTABLES_LEGACY` | Networking and netfilter | `m` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_CAIF` | Networking and netfilter | `m` | n | yes (`net/caif/Kconfig`) | no | Legacy WAN/radio protocol family; no use in a guest. |
| `CONFIG_CAIF_NETDEV` | Networking and netfilter | `m` | unset | yes (`net/caif/Kconfig`) | no | Legacy WAN/radio protocol family; no use in a guest. |
| `CONFIG_CAIF_USB` | Networking and netfilter | `m` | unset | yes (`net/caif/Kconfig`) | no | Legacy WAN/radio protocol family; no use in a guest. |
| `CONFIG_CAIF_VIRTIO` | Networking and netfilter | `m` | unset | yes (`drivers/net/caif/Kconfig`) | no | Legacy WAN/radio protocol family; no use in a guest. |
| `CONFIG_CAN_J1939` | Networking and netfilter | `m` | n | yes (`net/can/j1939/Kconfig`) | no | Automotive J1939-over-CAN protocol; no use in a guest. |
| `CONFIG_CEPH_LIB` | Networking and netfilter | `m` | n | yes (`net/ceph/Kconfig`) | no | Cluster, RDMA or legacy protocol family; no CI use. |
| `CONFIG_CEPH_LIB_USE_DNS_RESOLVER` | Networking and netfilter | `y` | unset | yes (`net/ceph/Kconfig`) | no | Cluster, RDMA or legacy protocol family; no CI use. |
| `CONFIG_CFG80211` | Networking and netfilter | `m` | unset | yes (`net/wireless/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_CFG80211_CRDA_SUPPORT` | Networking and netfilter | `y` | unset | yes (`net/wireless/Kconfig`) | no | Wireless regulatory option. |
| `CONFIG_CFG80211_DEBUGFS` | Networking and netfilter | `y` | unset | yes (`net/wireless/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_CFG80211_DEFAULT_PS` | Networking and netfilter | `y` | unset | yes (`net/wireless/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_CFG80211_REQUIRE_SIGNED_REGDB` | Networking and netfilter | `y` | unset | yes (`net/wireless/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_CFG80211_USE_KERNEL_REGDB_KEYS` | Networking and netfilter | `y` | unset | yes (`net/wireless/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_CFG80211_WEXT` | Networking and netfilter | `y` | unset | yes (`net/wireless/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_COMPAT_NETLINK_MESSAGES` | Networking and netfilter | `y` | unset | yes (`net/Kconfig`) | no | 32-bit compatibility; no 32-bit userspace in scope. |
| `CONFIG_GTP` | Networking and netfilter | `m` | n | yes (`drivers/net/Kconfig`) | no | Hypervisor-specific, mobile-core or hardware-bound device. |
| `CONFIG_HAMRADIO` | Networking and netfilter | `y` | n | yes (`net/ax25/Kconfig`) | no | Legacy WAN/radio protocol family; no use in a guest. |
| `CONFIG_HDLC_PPP` | Networking and netfilter | `m` | unset | yes (`drivers/net/wan/Kconfig`) | no | Serial/dial-up PPP family; PPPoL2TP not taken without PPP core. |
| `CONFIG_HSR` | Networking and netfilter | `m` | n | yes (`net/hsr/Kconfig`) | no | Legacy WAN/radio protocol family; no use in a guest. |
| `CONFIG_HYPERV_NET` | Networking and netfilter | `m` | unset | yes (`drivers/net/hyperv/Kconfig`) | no | Hypervisor-specific, mobile-core or hardware-bound device. |
| `CONFIG_HYPERV_VSOCKETS` | Networking and netfilter | `m` | unset | yes (`net/vmw_vsock/Kconfig`) | no | Hypervisor-specific, mobile-core or hardware-bound device. |
| `CONFIG_IEEE802154` | Networking and netfilter | `m` | n | yes (`net/ieee802154/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_IEEE802154_6LOWPAN` | Networking and netfilter | `m` | unset | yes (`net/ieee802154/6lowpan/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_IEEE802154_SOCKET` | Networking and netfilter | `m` | unset | yes (`net/ieee802154/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_IP6_NF_IPTABLES_LEGACY` | Networking and netfilter | `m` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_IPV6_ILA` | Networking and netfilter | `m` | n | yes (`net/ipv6/Kconfig`) | no | Exotic encapsulation or debug option; no CI evidence. |
| `CONFIG_IPV6_IOAM6_LWTUNNEL` | Networking and netfilter | `y` | n | yes (`net/ipv6/Kconfig`) | no | Exotic encapsulation or debug option; no CI evidence. |
| `CONFIG_IPV6_MIP6` | Networking and netfilter | `m` | n | yes (`net/ipv6/Kconfig`) | no | Exotic encapsulation or debug option; no CI evidence. |
| `CONFIG_IP_FIB_TRIE_STATS` | Networking and netfilter | `y` | n | yes (`net/ipv4/Kconfig`) | no | Exotic encapsulation or debug option; no CI evidence. |
| `CONFIG_IP_NF_IPTABLES_LEGACY` | Networking and netfilter | `m` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_LAPB` | Networking and netfilter | `m` | n | yes (`net/lapb/Kconfig`) | no | Legacy WAN/radio protocol family; no use in a guest. |
| `CONFIG_LLC2` | Networking and netfilter | `m` | n | yes (`net/llc/Kconfig`) | no | Cluster, RDMA or legacy protocol family; no CI use. |
| `CONFIG_MAC80211` | Networking and netfilter | `m` | unset | yes (`net/mac80211/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_MAC80211_DEBUGFS` | Networking and netfilter | `y` | unset | yes (`net/mac80211/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_MAC80211_HAS_RC` | Networking and netfilter | `y` | unset | yes (`net/mac80211/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_MAC80211_LEDS` | Networking and netfilter | `y` | unset | yes (`net/mac80211/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_MAC80211_MESH` | Networking and netfilter | `y` | unset | yes (`net/mac80211/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_MAC80211_MESSAGE_TRACING` | Networking and netfilter | `y` | unset | yes (`net/mac80211/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_MAC80211_RC_DEFAULT_MINSTREL` | Networking and netfilter | `y` | unset | yes (`net/mac80211/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_MAC80211_RC_MINSTREL` | Networking and netfilter | `y` | unset | yes (`net/mac80211/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_MAC802154` | Networking and netfilter | `m` | unset | yes (`net/mac802154/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_MCTP` | Networking and netfilter | `y` | n | yes (`net/mctp/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_MCTP_FLOWS` | Networking and netfilter | `y` | unset | yes (`net/mctp/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_NCSI_OEM_CMD_GET_MAC` | Networking and netfilter | `y` | unset | yes (`net/ncsi/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_NETFILTER_BPF_LINK` | Networking and netfilter | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_NETFILTER_XTABLES_LEGACY` | Networking and netfilter | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_NETFILTER_XT_TARGET_LED` | Networking and netfilter | `m` | unset | yes (`net/netfilter/Kconfig`) | no | LED netfilter target; a Firecracker guest has no LED subsystem. |
| `CONFIG_NETROM` | Networking and netfilter | `m` | unset | yes (`net/ax25/Kconfig`) | no | Legacy WAN/radio protocol family; no use in a guest. |
| `CONFIG_NET_9P_RDMA` | Networking and netfilter | `m` | unset | yes (`net/9p/Kconfig`) | no | RDMA transport; a Firecracker guest has no RDMA device. |
| `CONFIG_NET_DEVLINK` | Networking and netfilter | `y` | unset | yes (`net/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA` | Networking and netfilter | `m` | n | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_AR9331` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_BRCM` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_BRCM_COMMON` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_BRCM_LEGACY` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_BRCM_PREPEND` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_DSA` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_DSA_COMMON` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_EDSA` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_GSWIP` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_KSZ` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_LAN9303` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_MTK` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_OCELOT` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_OCELOT_8021Q` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_QCA` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_RTL4_A` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_RTL8_4` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_RZN1_A5PSW` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_SJA1105` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_TRAILER` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_DSA_TAG_XRS700X` | Networking and netfilter | `m` | unset | yes (`net/dsa/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NET_IFE` | Networking and netfilter | `m` | n | yes (`net/ife/Kconfig`) | no | Exotic encapsulation or debug option; no CI evidence. |
| `CONFIG_NET_NCSI` | Networking and netfilter | `y` | n | yes (`net/ncsi/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_NET_NSH` | Networking and netfilter | `m` | n | yes (`net/nsh/Kconfig`) | no | Exotic encapsulation or debug option; no CI evidence. |
| `CONFIG_NET_SCH_BPF` | Networking and netfilter | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_NET_SCH_DUALPI2` | Networking and netfilter | `m` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_NET_SCH_MQPRIO_LIB` | Networking and netfilter | `m` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_NET_SELFTESTS` | Networking and netfilter | `y` | unset | yes (`net/Kconfig`) | no | Test or debug option. |
| `CONFIG_NET_SWITCHDEV` | Networking and netfilter | `y` | n | yes (`net/switchdev/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_NFC` | Networking and netfilter | `m` | n | yes (`net/nfc/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_NFC_DIGITAL` | Networking and netfilter | `m` | unset | yes (`net/nfc/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_NFC_HCI` | Networking and netfilter | `m` | unset | yes (`net/nfc/hci/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_NFC_NCI` | Networking and netfilter | `m` | unset | yes (`net/nfc/nci/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_NFC_NCI_SPI` | Networking and netfilter | `m` | unset | yes (`net/nfc/nci/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_NFC_NCI_UART` | Networking and netfilter | `m` | unset | yes (`net/nfc/nci/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_NFC_SHDLC` | Networking and netfilter | `y` | unset | yes (`net/nfc/hci/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_NFT_COMPAT_ARP` | Networking and netfilter | `m` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_NF_CONNTRACK_OVS` | Networking and netfilter | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_NF_NAT_OVS` | Networking and netfilter | `y` | unset | no (absent in 6.1) | n/a | Option exists in Azure 6.17 but not in the 6.1.175 Kconfig tree (renamed or 6.17-only). |
| `CONFIG_NTB_NETDEV` | Networking and netfilter | `m` | unset | yes (`drivers/net/Kconfig`) | no | Hypervisor-specific, mobile-core or hardware-bound device. |
| `CONFIG_OPENVSWITCH` | Networking and netfilter | `m` | n | yes (`net/openvswitch/Kconfig`) | no | Open vSwitch datapath: large and no workflow evidence yet. |
| `CONFIG_OPENVSWITCH_GENEVE` | Networking and netfilter | `m` | unset | yes (`net/openvswitch/Kconfig`) | no | Open vSwitch datapath: large and no workflow evidence yet. |
| `CONFIG_OPENVSWITCH_GRE` | Networking and netfilter | `m` | unset | yes (`net/openvswitch/Kconfig`) | no | Open vSwitch datapath: large and no workflow evidence yet. |
| `CONFIG_OPENVSWITCH_VXLAN` | Networking and netfilter | `m` | unset | yes (`net/openvswitch/Kconfig`) | no | Open vSwitch datapath: large and no workflow evidence yet. |
| `CONFIG_PAGE_POOL_STATS` | Networking and netfilter | `y` | n | yes (`net/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_PHONET` | Networking and netfilter | `m` | n | yes (`net/phonet/Kconfig`) | no | Legacy WAN/radio protocol family; no use in a guest. |
| `CONFIG_PPP` | Networking and netfilter | `y` | n | yes (`drivers/net/ppp/Kconfig`) | no | Serial/dial-up PPP family; PPPoL2TP not taken without PPP core. |
| `CONFIG_PPPOATM` | Networking and netfilter | `m` | unset | yes (`drivers/net/ppp/Kconfig`) | no | Serial/dial-up PPP family; PPPoL2TP not taken without PPP core. |
| `CONFIG_PPPOE` | Networking and netfilter | `m` | unset | yes (`drivers/net/ppp/Kconfig`) | no | Serial/dial-up PPP family; PPPoL2TP not taken without PPP core. |
| `CONFIG_PPPOL2TP` | Networking and netfilter | `m` | unset | yes (`drivers/net/ppp/Kconfig`) | no | Serial/dial-up PPP family; PPPoL2TP not taken without PPP core. |
| `CONFIG_PPP_ASYNC` | Networking and netfilter | `m` | unset | yes (`drivers/net/ppp/Kconfig`) | no | Serial/dial-up PPP family; PPPoL2TP not taken without PPP core. |
| `CONFIG_PPP_BSDCOMP` | Networking and netfilter | `m` | unset | yes (`drivers/net/ppp/Kconfig`) | no | Serial/dial-up PPP family; PPPoL2TP not taken without PPP core. |
| `CONFIG_PPP_DEFLATE` | Networking and netfilter | `m` | unset | yes (`drivers/net/ppp/Kconfig`) | no | Serial/dial-up PPP family; PPPoL2TP not taken without PPP core. |
| `CONFIG_PPP_FILTER` | Networking and netfilter | `y` | unset | yes (`drivers/net/ppp/Kconfig`) | no | Serial/dial-up PPP family; PPPoL2TP not taken without PPP core. |
| `CONFIG_PPP_MPPE` | Networking and netfilter | `m` | unset | yes (`drivers/net/ppp/Kconfig`) | no | Serial/dial-up PPP family; PPPoL2TP not taken without PPP core. |
| `CONFIG_PPP_MULTILINK` | Networking and netfilter | `y` | unset | yes (`drivers/net/ppp/Kconfig`) | no | Serial/dial-up PPP family; PPPoL2TP not taken without PPP core. |
| `CONFIG_PPP_SYNC_TTY` | Networking and netfilter | `m` | unset | yes (`drivers/net/ppp/Kconfig`) | no | Serial/dial-up PPP family; PPPoL2TP not taken without PPP core. |
| `CONFIG_QRTR` | Networking and netfilter | `m` | n | yes (`net/qrtr/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_QRTR_MHI` | Networking and netfilter | `m` | unset | yes (`net/qrtr/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_QRTR_SMD` | Networking and netfilter | `m` | unset | yes (`net/qrtr/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_QRTR_TUN` | Networking and netfilter | `m` | unset | yes (`net/qrtr/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_RDS` | Networking and netfilter | `m` | n | yes (`net/rds/Kconfig`) | no | Cluster, RDMA or legacy protocol family; no CI use. |
| `CONFIG_RDS_RDMA` | Networking and netfilter | `m` | unset | yes (`net/rds/Kconfig`) | no | Cluster, RDMA or legacy protocol family; no CI use. |
| `CONFIG_RDS_TCP` | Networking and netfilter | `m` | unset | yes (`net/rds/Kconfig`) | no | Cluster, RDMA or legacy protocol family; no CI use. |
| `CONFIG_RFKILL` | Networking and netfilter | `y` | n | yes (`net/rfkill/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_RFKILL_GPIO` | Networking and netfilter | `m` | unset | yes (`net/rfkill/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_RFKILL_INPUT` | Networking and netfilter | `y` | unset | yes (`net/rfkill/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_RFKILL_LEDS` | Networking and netfilter | `y` | unset | yes (`net/rfkill/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_ROSE` | Networking and netfilter | `m` | unset | yes (`net/ax25/Kconfig`) | no | Legacy WAN/radio protocol family; no use in a guest. |
| `CONFIG_RXKAD` | Networking and netfilter | `y` | unset | yes (`net/rxrpc/Kconfig`) | no | Cluster, RDMA or legacy protocol family; no CI use. |
| `CONFIG_SLIP` | Networking and netfilter | `m` | n | yes (`drivers/net/slip/Kconfig`) | no | Serial/dial-up PPP family; PPPoL2TP not taken without PPP core. |
| `CONFIG_SLIP_COMPRESSED` | Networking and netfilter | `y` | unset | yes (`drivers/net/slip/Kconfig`) | no | Serial/dial-up PPP family; PPPoL2TP not taken without PPP core. |
| `CONFIG_SLIP_MODE_SLIP6` | Networking and netfilter | `y` | unset | yes (`drivers/net/slip/Kconfig`) | no | Serial/dial-up PPP family; PPPoL2TP not taken without PPP core. |
| `CONFIG_SLIP_SMART` | Networking and netfilter | `y` | unset | yes (`drivers/net/slip/Kconfig`) | no | Serial/dial-up PPP family; PPPoL2TP not taken without PPP core. |
| `CONFIG_SMC` | Networking and netfilter | `m` | unset | yes (`net/smc/Kconfig`) | no | Cluster, RDMA or legacy protocol family; no CI use. |
| `CONFIG_SMC_DIAG` | Networking and netfilter | `m` | unset | yes (`net/smc/Kconfig`) | no | Cluster, RDMA or legacy protocol family; no CI use. |
| `CONFIG_SOCK_VALIDATE_XMIT` | Networking and netfilter | `y` | unset | yes (`net/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_SUNRPC_DEBUG` | Networking and netfilter | `y` | n | yes (`net/sunrpc/Kconfig`) | no | Test or debug option. |
| `CONFIG_SUNRPC_XPRT_RDMA` | Networking and netfilter | `m` | unset | yes (`net/sunrpc/Kconfig`) | no | RDMA transport; a Firecracker guest has no RDMA device. |
| `CONFIG_TIPC` | Networking and netfilter | `m` | n | yes (`net/tipc/Kconfig`) | no | Cluster, RDMA or legacy protocol family; no CI use. |
| `CONFIG_TIPC_CRYPTO` | Networking and netfilter | `y` | unset | yes (`net/tipc/Kconfig`) | no | Cluster, RDMA or legacy protocol family; no CI use. |
| `CONFIG_TIPC_DIAG` | Networking and netfilter | `m` | unset | yes (`net/tipc/Kconfig`) | no | Cluster, RDMA or legacy protocol family; no CI use. |
| `CONFIG_TIPC_MEDIA_UDP` | Networking and netfilter | `y` | unset | yes (`net/tipc/Kconfig`) | no | Cluster, RDMA or legacy protocol family; no CI use. |
| `CONFIG_TLS_DEVICE` | Networking and netfilter | `y` | n | yes (`net/tls/Kconfig`) | no | Hardware switch, offload or device-management framework. |
| `CONFIG_VMWARE_VMCI_VSOCKETS` | Networking and netfilter | `m` | unset | yes (`net/vmw_vsock/Kconfig`) | no | Hypervisor-specific, mobile-core or hardware-bound device. |
| `CONFIG_VSOCKMON` | Networking and netfilter | `m` | n | yes (`drivers/net/Kconfig`) | no | Hypervisor-specific, mobile-core or hardware-bound device. |
| `CONFIG_WANT_COMPAT_NETLINK_MESSAGES` | Networking and netfilter | `y` | unset | yes (`net/Kconfig`) | no | 32-bit compatibility; no 32-bit userspace in scope. |
| `CONFIG_WEXT_CORE` | Networking and netfilter | `y` | unset | yes (`net/wireless/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_WEXT_PROC` | Networking and netfilter | `y` | unset | yes (`net/wireless/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_WIRELESS` | Networking and netfilter | `y` | n | yes (`net/Kconfig`) | no | Wireless, radio, NFC or BMC/hardware-bound protocol family. |
| `CONFIG_X25` | Networking and netfilter | `m` | n | yes (`net/x25/Kconfig`) | no | Legacy WAN/radio protocol family; no use in a guest. |
| `CONFIG_XDP_SOCKETS_DIAG` | Networking and netfilter | `m` | n | yes (`net/xdp/Kconfig`) | no | Exotic encapsulation or debug option; no CI evidence. |

## Not tabled

2,510 candidates were not tabled because they are hardware or platform drivers
or belong to areas outside the approved list (for example `drivers/hwmon`, `drivers/media`,
`drivers/gpu`, `sound/`, and the CAN, WWAN, MDIO, and switch drivers). The largest groups:

| Kconfig location | Candidates |
|---|---:|
| `drivers/net/` | 293 |
| `drivers/hwmon/` | 175 |
| `drivers/media/` | 125 |
| `drivers/mfd/` | 101 |
| `drivers/platform/` | 100 |
| `drivers/scsi/` | 91 |
| `drivers/gpio/` | 74 |
| `drivers/watchdog/` | 64 |
| `drivers/gpu/` | 61 |
| `drivers/ata/` | 58 |
| `drivers/input/` | 54 |
| `drivers/i2c/` | 49 |
| `arch/x86/` | 49 |
| `drivers/video/` | 47 |

Every candidate under `net/` is in the table. Under `drivers/net/`, only the virtual and
tunnel devices are in the table; the rest are hardware.

