/* Beacon. Catch eight sparks with the wings of the ship before losing
 * three. A freestanding Xbox guest, using only kernel imports and DMA.
 * No SDK, external assets or emulator-specific input/output channels. */
typedef unsigned int u32;
typedef unsigned char u8;
#define STDCALL __attribute__((stdcall))
extern void *(STDCALL *allocate)(u32);
extern void (STDCALL *display)(u32, u32, u32, u32, u32, u32);
extern void (STDCALL *stall)(u32);
#define REG(addr) (*(volatile u32 *)(addr))
#define USB(offset) REG(0xfed00000 + (offset))
#define PCM(offset) (*(volatile u8 *)(0xfec00110 + (offset)))
#define PHYS(ptr) ((u32)(ptr) & 0x03ffffff)

static volatile u32 *dma;
static u32 *screen;

/* The best catch count is a single byte on E:. A synchronous FILE_OPEN_IF
 * writes from offset zero without truncating the old record first. */
typedef struct { unsigned short length, capacity; const char *data; } Name;
typedef struct { u32 root; const Name *name; u32 flags; } Attributes;
typedef struct { u32 status, transferred; } Io;
extern int (STDCALL *NtCreateFile)(u32 *, u32, const Attributes *, Io *, u32, u32, u32, u32, u32);
typedef int (STDCALL *Transfer)(u32, u32, u32, u32, Io *, u8 *, u32, u32);
extern Transfer NtReadFile, NtWriteFile;
extern int (STDCALL *NtClose)(u32);

static int record(int write, u8 *value) {
    static const char path[] = "\\Device\\Harddisk0\\Partition1\\UDATA\\Beacon.sav";
    static const Name name = {sizeof path - 1, sizeof path, path};
    static const Attributes attributes = {0, &name, 0x40};
    Io io;
    u32 handle;
    /* SYNCHRONIZE with FILE_WRITE_DATA or FILE_READ_DATA. Open a regular
     * file for synchronous I/O, creating it only on a new best. */
    if (NtCreateFile(&handle, 0x100000 | (write ? 2 : 1), &attributes, &io,
                     0, 0x80, 0, write ? 3 : 1, 0x60) != 0) return 0;
    Transfer transfer = write ? NtWriteFile : NtReadFile;
    int status = transfer(handle, 0, 0, 0, &io, value, 1, 0);
    int closed = NtClose(handle);
    return !status && !closed && io.transferred == 1;
}

/* One OHCI control ED, with setup and status TDs. The controller
 * writes completed TDs back to the HCCA at the end of each USB frame. */
static void control(u32 address, u32 setup, u32 index) {
    dma[96] = setup;
    dma[97] = index;
    dma[68] = 0xf2e00000;
    dma[69] = PHYS(dma + 96);
    dma[70] = PHYS(dma + 72);
    dma[71] = PHYS(dma + 96) + 7;
    dma[72] = 0xf3100000;
    dma[73] = 0;
    dma[74] = PHYS(dma + 76);
    dma[75] = 0;
    dma[64] = (8 << 16) | address;
    dma[65] = PHYS(dma + 76);
    dma[66] = PHYS(dma + 68);
    USB(0x20) = PHYS(dma + 64);
    USB(8) = 2;
    stall(2000);
    USB(12) = 2;
}

static void connect(void) {
    USB(0x18) = PHYS(dma);
    USB(4) = 0x90;                 /* operational, control list */
    stall(1000);                   /* wait for the first frame */
    USB(0x5c) = 16;                /* reset front port 1 */
    stall(16000);
    control(0, 0x10500, 0);        /* address 1 for the hub */
    control(1, 0x10900, 0);
    control(1, 0x40323, 1);        /* reset the hub's captive port */
    stall(16000);
    control(0, 0x20500, 0);        /* address 2 for the pad */
    control(2, 0x10900, 0);
    for (int i = 0; i < 32; i++) dma[i] = PHYS(dma + 80);
    dma[80] = (32 << 16) | (2 << 11) | (2 << 7) | 2;
    dma[81] = dma[82] = PHYS(dma + 88);
    USB(4) = 0x84;                 /* periodic list */
}

static void poll(void) {
    if ((dma[82] & ~3u) != dma[81]) return;
    USB(12) = 2;
    dma[84] = 0xf0100000;
    dma[85] = PHYS(dma + 100);
    dma[86] = dma[81];
    dma[87] = dma[85] + 19;
    dma[82] = PHYS(dma + 84) | (dma[82] & 2);
}

/* A short, decaying square pulse through AC'97 PCM out. */
static void ping(u32 period) {
    PCM(11) = 2;
    for (int i = 0; i < 2400; i++) {
        int amplitude = (2400 - i) * 2;
        u32 v = ((i / period & 1) ? -amplitude : amplitude) & 65535;
        dma[1024 + i] = v | (v << 16);
    }
    dma[128] = PHYS(dma + 1024);
    dma[129] = 4800;
    REG(0xfec00110) = PHYS(dma + 128);
    PCM(5) = 0;
    PCM(11) = 1;
}

#define SKY 0x091530
#define MINT 0x59ffd4
#define GOLD 0xffc15e
#define WHITE 0xfff9df
#define CORAL 0xff6264
static void box(int x, int y, int w, int h, u32 color) {
    while (h-- > 0) {
        u32 *out = screen + y++ * 720 + x;
        int n = w;
        __asm__ volatile ("rep stosl" : "+D"(out), "+c"(n) : "a"(color) : "memory");
    }
}

/* Five by five lettering, one five-bit mask per row. */
#define GLYPH(a,b,c,d,e) ((a)<<20 | (b)<<15 | (c)<<10 | (d)<<5 | (e))
static const u32 font[] = {
    ['0']=GLYPH(14,17,17,17,14), ['1']=GLYPH(4,12,4,4,14),
    ['2']=GLYPH(30,1,14,16,31),  ['3']=GLYPH(30,1,14,1,30),
    ['4']=GLYPH(18,18,31,2,2),   ['5']=GLYPH(31,16,30,1,30),
    ['6']=GLYPH(14,16,30,17,14), ['7']=GLYPH(31,1,2,4,4),
    ['8']=GLYPH(14,17,14,17,14),
    ['A']=GLYPH(14,17,31,17,17), ['B']=GLYPH(30,17,30,17,30),
    ['C']=GLYPH(15,16,16,16,15), ['E']=GLYPH(31,16,30,16,31),
    ['I']=GLYPH(31,4,4,4,31),    ['N']=GLYPH(17,25,21,19,17),
    ['O']=GLYPH(14,17,17,17,14), ['R']=GLYPH(30,17,30,18,17),
    ['S']=GLYPH(15,16,14,1,30),  ['T']=GLYPH(31,4,4,4,4),
    ['W']=GLYPH(17,17,21,21,10), ['Y']=GLYPH(17,10,4,4,4)
};
static void text(int x, int y, int size, const char *s, u32 color) {
    while (*s) {
        int glyph = font[(u8)*s++];
        for (int i = 0; i < 25; i++)
            if (glyph & (1 << (24-i)))
                box(x + i%5*size, y + i/5*size, size, size, color);
        x += 6*size;
    }
}

static void hud(int score, int lives, int best, int saved) {
    char number[] = {'0' + best, 0};
    box(538, 36, 10, 10, SKY);
    text(538, 36, 2, number, saved ? GOLD : CORAL);
    for (int i = 0; i < 8; i++)
        box(272+i*23, 36, 16, 10, i < score ? GOLD : 0x26416b);
    for (int i = 0; i < 3; i++) {
        int x = 592+i*30;
        u32 color = i < lives ? CORAL : 0x26416b;
        box(x, 35, 18, 8, color);
        box(x+3, 32, 4, 3, color);
        box(x+11, 32, 4, 3, color);
        box(x+3, 43, 12, 4, color);
        box(x+6, 47, 6, 3, color);
    }
}

__attribute__((section(".entry"))) void start(void) {
    dma = allocate(16384);
    screen = allocate(720 * 480 * 4);
    if (!dma || !screen) return;
    for (int i = 0; i < 1024; i++) dma[i] = 0;
    connect();
    REG(0xfec0012c) = 2;
    display(0xfd000000, 0, 0x0802021a, 0x1e, 720*4, PHYS(screen));
    u32 seed = 193;
    u8 best = 0;
    int saved = 1;
    if (!record(0, &best) || best > 8) best = 0;
    for (;;) {
        box(0, 0, 720, 480, SKY);
        text(44, 33, 3, "BEACON", WHITE);
        text(482, 36, 2, "BEST", WHITE);
        box(44, 68, 632, 2, 0x26416b);
        for (int i = 0; i < 65; i++)
            box(46 + i*201%626, 80 + i*i*73%312, 2, 2, 0x436497);
        box(44, 445, 632, 2, 0x26416b);
        int score = 0, lives = 3, ship = 360, x = 360, y = 93;
        hud(score, lives, best, saved);
        while (lives && score < 8) {
            poll();
            unsigned buttons = dma[100] >> 16;
            int stick = (short)dma[103];
            box(ship-45, 409, 90, 30, SKY);
            if ((buttons & 4) || stick < -9000) ship -= 8 + score;
            if ((buttons & 8) || stick > 9000) ship += 8 + score;
            if (ship < 90) ship = 90;
            if (ship > 630) ship = 630;
            box(ship-44, 415, 88, 6, MINT);
            box(ship-44, 409, 6, 6, WHITE);
            box(ship+38, 409, 6, 6, WHITE);
            box(ship-25, 421, 50, 5, 0x2cb6ab);
            box(ship-10, 426, 20, 6, MINT);
            box(ship-4, 432, 8, 6, WHITE);
            box(x-11, y-11, 23, 23, SKY);
            y += 3 + score / 2;
            if (y >= 398) {
                if (ship-44 <= x && x <= ship+44) { score++; ping(26); }
                else { lives--; ping(134); }
                if (score > best) {
                    best = score;
                    saved = record(1, &best);
                }
                hud(score, lives, best, saved);
                if (!lives || score == 8) break;
                seed = seed * 1664525u + 1013904223u;
                x = 80 + (seed >> 8) % 560;
                y = 93;
            }
            box(x-2, y-10, 5, 21, GOLD);
            box(x-10, y-2, 21, 5, GOLD);
            box(x-6, y-6, 13, 13, GOLD);
            box(x-3, y-3, 7, 7, WHITE);
            stall(16666);
        }
        box(200, 150, 320, 170, 0x172b52);
        text(lives ? 284 : 230, 184, 9, lives ? "WIN" : "RETRY", lives ? MINT : CORAL);
        text(278, 270, 4, "A START", WHITE);
        do { poll(); stall(16666); } while (!(dma[101] & 255) && !(dma[100] & (16 << 16)));
    }
}
