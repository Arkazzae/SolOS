/*
 * Reboots with a restart command for the firmware, which BusyBox reboot
 * cannot pass: "0 tryboot" starts the system slot on trial once (A/B
 * updates, see S90slot).
 *
 *   sol-reboot "0 tryboot"
 */
#include <linux/reboot.h>
#include <stdio.h>
#include <sys/syscall.h>
#include <unistd.h>

int main(int argc, char **argv)
{
	if (argc != 2) {
		fprintf(stderr, "usage: %s RESTART_COMMAND\n", argv[0]);
		return 2;
	}
	sync();
	syscall(SYS_reboot, LINUX_REBOOT_MAGIC1, LINUX_REBOOT_MAGIC2,
		LINUX_REBOOT_CMD_RESTART2, argv[1]);
	perror("reboot");
	return 1;
}
