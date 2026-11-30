/* Test-only SDL event source. Feed g (Guide), r (right), a or b into a FIFO. */
#include <SDL3/SDL.h>
#include <dlfcn.h>
#include <fcntl.h>
#include <stdlib.h>
#include <unistd.h>

bool SDL_WaitEventTimeout(SDL_Event *event, Sint32 ms) {
    static bool (*wait_sdl)(SDL_Event *, Sint32);
    static int fifo = -2;
    if (!wait_sdl) wait_sdl = dlsym(RTLD_NEXT, "SDL_WaitEventTimeout");
    if (fifo == -2) {
        const char *path = getenv("NIRIPLAY_SMOKE_PAD");
        fifo = path ? open(path, O_RDWR | O_NONBLOCK | O_CLOEXEC) : -1;
    }
    char key;
    if (event && fifo >= 0 && read(fifo, &key, 1) == 1) {
        SDL_GamepadButton button = SDL_GAMEPAD_BUTTON_INVALID;
        switch (key) {
            case 'g': button = SDL_GAMEPAD_BUTTON_GUIDE; break;
            case 'r': button = SDL_GAMEPAD_BUTTON_DPAD_RIGHT; break;
            case 'a': button = SDL_GAMEPAD_BUTTON_SOUTH; break;
            case 'b': button = SDL_GAMEPAD_BUTTON_EAST; break;
        }
        if (button != SDL_GAMEPAD_BUTTON_INVALID) {
            *event = (SDL_Event){ .gbutton = {
                .type = SDL_EVENT_GAMEPAD_BUTTON_DOWN, .which = 4242,
                .button = button, .down = true,
            }};
            return true;
        }
    }
    return wait_sdl(event, ms);
}
