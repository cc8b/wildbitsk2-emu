// One independent YMF262 per machine. Only the emulation thread calls ymfm.
#include "ymfm_opl.h"
#include <cstdint>
#include <new>

struct Opl {
    ymfm::ymfm_interface bus;
    ymfm::ymf262 chip;
    Opl() : chip(bus) { chip.reset(); }
};

extern "C" Opl *k2_opl_new() { return new (std::nothrow) Opl; }
extern "C" void k2_opl_delete(Opl *opl) { delete opl; }

extern "C" void k2_opl_write(Opl *opl, uint8_t port, uint8_t value) {
    opl->chip.write(port, value);
}

extern "C" void k2_opl_tick(Opl *opl, float *lr) {
    ymfm::ymf262::output_data sample;
    opl->chip.generate(&sample);
    lr[0] = float(sample.data[0]) / 32768.0f;
    lr[1] = float(sample.data[1]) / 32768.0f;
}
