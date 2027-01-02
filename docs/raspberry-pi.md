# Raspberry Pi builds

The default target is Raspberry Pi Zero 2 W. Use `BOARD=rpi5` for Raspberry Pi 5
Model B. The Pi 5 build uses an AArch64 Cortex-A76 toolchain, the BCM2712
kernel, KMS and Mesa V3D. It boots via the board EEPROM. The two targets have
separate output directories and share the Buildroot download cache.

## Build a release

Use a Linux build host. The following commands match the Ubuntu 24.04 image
jobs in [Build and test](../.github/workflows/build.yml). Buildroot and the
kernel sources are pinned by the project.

```sh
sudo apt-get update
sudo apt-get install -y bc bison build-essential cpio file flex gawk libssl-dev rsync unzip wget qemu-user squashfs-tools
make BOARD=rpi5 update
make BOARD=rpi5 test-image
```

For a Zero 2 W, substitute `BOARD=zero2w` in both commands. The release files
are in `output/rpi5-release/images/` or `output/zero2w-release/images/`.
Run `sha256sum -c SHA256SUMS` from that directory before using the files.

| File in a build directory | Use |
| --- | --- |
| `sdcard.img` | Write to a spare card for that board. This erases its contents. |
| `sol-update-rpi5.tar` or `sol-update-zero2w.tar` | Upload to the matching console through the web panel. |
| `SHA256SUMS` | Verify both files in the same directory. |

GitHub Actions keeps the two builds in separate artifacts named
`sol-rpi5-<commit>` and `sol-zero2w-<commit>`. On version tags the release
job renames the Pi 5 image to `sdcard-rpi5.img`, keeps the original
`sdcard.img` name for Zero 2 W and publishes one checksum list for all four
downloads.

## What the tests cover

The image test checks the partition table, files in the boot slot, board
identity, absence of development credentials and all native system IDs and their console artwork.
It uses QEMU user mode to run the shipped binaries, then installs a regular
update into slot B and a trial update into slot A on temporary files.
These checks do not boot a physical card or exercise HDMI, audio or pads.

For a separate development build, provide a public SSH key and use a
different card. Keep the private key on the development machine.

```sh
make BOARD=rpi5 VARIANT=dev SOL_SSH_KEY="$HOME/.ssh/id_ed25519.pub"
```

The development image is in `output/rpi5/images/`. Its USB network link uses
`root@192.168.8.1` on Pi 5 and `root@192.168.7.1` on Zero 2 W. A release
image has no development link. For offscreen tests on the board see the
[host verification instructions](host.md#tools-and-verification).
