/*
 * Presses keys on a virtual keyboard, to drive the frontend without a pad:
 * it creates an input device through uinput, as a pad connecting does,
 * presses the keys in turn and removes the device. Development builds only.
 *
 *   sol-input [-d MS] KEY...
 *
 * KEY is left, right, up, down, a, b, x, y, lb, rb, lt, rt, menu, view or
 * guide (the Xbox button), as the keys solui reads for them; hold:KEY:MS
 * holds it down for MS milliseconds (a held direction repeats). -d sets
 * the pause between keys (300 ms).
 */
#include <errno.h>
#include <fcntl.h>
#include <linux/uinput.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

static const struct {
	const char *name;
	int code;
} keys[] = {
	{ "left", KEY_LEFT },	{ "right", KEY_RIGHT }, { "up", KEY_UP },     { "down", KEY_DOWN },
	{ "a", KEY_ENTER },	{ "b", KEY_ESC },	{ "lb", KEY_PAGEUP }, { "rb", KEY_PAGEDOWN },
	{ "x", KEY_X },		{ "y", KEY_Y },		{ "lt", KEY_1 },      { "rt", KEY_3 },
	{ "menu", KEY_M },	{ "view", KEY_V },	{ "guide", KEY_H },
};
#define NKEYS (int)(sizeof keys / sizeof keys[0])

static int code_of(const char *name, size_t len)
{
	for (int i = 0; i < NKEYS; i++)
		if (strlen(keys[i].name) == len && !strncmp(keys[i].name, name, len))
			return keys[i].code;
	return -1;
}

static void emit(int fd, int type, int code, int value)
{
	struct input_event e = { .type = type, .code = code, .value = value };

	if (write(fd, &e, sizeof e) != sizeof e)
		perror("sol-input: write");
}

static void press(int fd, int code, int value)
{
	emit(fd, EV_KEY, code, value);
	emit(fd, EV_SYN, SYN_REPORT, 0);
}

int main(int argc, char **argv)
{
	int pause = 300, first = 1;

	if (argc > 2 && !strcmp(argv[1], "-d")) {
		pause = atoi(argv[2]);
		first = 3;
	}
	if (first >= argc) {
		fprintf(stderr, "usage: %s [-d MS] KEY... (left right up down a b lb rb, hold:KEY:MS)\n", argv[0]);
		return 2;
	}

	int fd = open("/dev/uinput", O_WRONLY | O_NONBLOCK);
	if (fd < 0 && errno == ENOENT && system("modprobe uinput") == 0)
		fd = open("/dev/uinput", O_WRONLY | O_NONBLOCK);
	if (fd < 0) {
		perror("sol-input: /dev/uinput");
		return 1;
	}
	ioctl(fd, UI_SET_EVBIT, EV_KEY);
	for (int i = 0; i < NKEYS; i++)
		ioctl(fd, UI_SET_KEYBIT, keys[i].code);
	struct uinput_setup setup = {
		.id = { .bustype = BUS_VIRTUAL, .vendor = 0x5013, .product = 1 },
		.name = "sol-input",
	};
	if (ioctl(fd, UI_DEV_SETUP, &setup) < 0 || ioctl(fd, UI_DEV_CREATE) < 0) {
		perror("sol-input: uinput");
		return 1;
	}
	/* Time for the frontend to find the new device. */
	usleep(500 * 1000);

	for (int i = first; i < argc; i++) {
		const char *key = argv[i];
		size_t len = strlen(key);
		int hold = 50;

		if (!strncmp(key, "hold:", 5)) {
			key += 5;
			const char *ms = strchr(key, ':');
			len = ms ? (size_t)(ms - key) : strlen(key);
			hold = ms ? atoi(ms + 1) : 1000;
		}
		int code = code_of(key, len);
		if (code < 0) {
			fprintf(stderr, "sol-input: unknown key %s\n", argv[i]);
			continue;
		}
		press(fd, code, 1);
		usleep(hold * 1000);
		press(fd, code, 0);
		usleep(pause * 1000);
	}

	ioctl(fd, UI_DEV_DESTROY);
	close(fd);
	return 0;
}
