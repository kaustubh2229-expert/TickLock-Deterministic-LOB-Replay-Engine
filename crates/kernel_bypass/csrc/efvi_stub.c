#include <stdint.h>
#include <stddef.h>

struct kb_efvi_ctx { uint8_t unavailable; };
struct kb_efvi_rx_slot {
    const uint8_t* data;
    uint32_t len;
    uint32_t pkt_id;
    uint64_t hw_ts_ns;
};

struct kb_efvi_ctx* kb_efvi_open(const char* iface_name, uint32_t ring_capacity,
    uint8_t enable_hw_ts, int* out_err) {
    (void)iface_name; (void)ring_capacity; (void)enable_hw_ts;
    if (out_err) *out_err = -95;
    return NULL;
}
uint32_t kb_efvi_poll_rx_burst(struct kb_efvi_ctx* ctx, struct kb_efvi_rx_slot* slots, uint32_t max_slots) {
    (void)ctx; (void)slots; (void)max_slots; return 0;
}
void kb_efvi_repost_rx_bulk(struct kb_efvi_ctx* ctx, const struct kb_efvi_rx_slot* slots, uint32_t count) {
    (void)ctx; (void)slots; (void)count;
}
int kb_efvi_transmit(struct kb_efvi_ctx* ctx, uint64_t dma_addr, uint16_t len, uint32_t request_id) {
    (void)ctx; (void)dma_addr; (void)len; (void)request_id; return -95;
}
void kb_efvi_close(struct kb_efvi_ctx* ctx) { (void)ctx; }
