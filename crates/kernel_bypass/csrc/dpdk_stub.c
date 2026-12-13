#include <stdint.h>
#include <stddef.h>

struct rte_mbuf { uint8_t unavailable; };
struct rte_mempool { uint8_t unavailable; };
struct rte_ring { uint8_t unavailable; };

int kb_rte_eal_init(int argc, char** argv) { (void)argc; (void)argv; return -95; }
int kb_rte_eal_cleanup(void) { return 0; }
struct rte_mempool* kb_rte_pktmbuf_pool_create(const char* name, unsigned n,
    unsigned cache_size, uint16_t priv_size, uint16_t data_room_size, int socket_id) {
    (void)name; (void)n; (void)cache_size; (void)priv_size; (void)data_room_size; (void)socket_id;
    return NULL;
}
void kb_rte_mempool_free(struct rte_mempool* mp) { (void)mp; }
int kb_rte_eth_dev_socket_id(uint16_t port_id) { (void)port_id; return -95; }
int kb_rte_eth_dev_configure_rx(uint16_t port_id, uint16_t nb_rx_q, uint16_t nb_tx_q, uint8_t enable_rss) {
    (void)port_id; (void)nb_rx_q; (void)nb_tx_q; (void)enable_rss; return -95;
}
int kb_rte_eth_rx_queue_setup(uint16_t port_id, uint16_t queue_id, uint16_t nb_desc,
    unsigned socket_id, struct rte_mempool* mp) {
    (void)port_id; (void)queue_id; (void)nb_desc; (void)socket_id; (void)mp; return -95;
}
int kb_rte_eth_dev_start(uint16_t port_id) { (void)port_id; return -95; }
int kb_rte_eth_dev_stop(uint16_t port_id) { (void)port_id; return 0; }
int kb_rte_eth_promiscuous_enable(uint16_t port_id) { (void)port_id; return -95; }
uint16_t kb_rte_eth_rx_burst(uint16_t port_id, uint16_t queue_id, struct rte_mbuf** pkts, uint16_t n) {
    (void)port_id; (void)queue_id; (void)pkts; (void)n; return 0;
}
uint16_t kb_rte_eth_tx_burst(uint16_t port_id, uint16_t queue_id, struct rte_mbuf** pkts, uint16_t n) {
    (void)port_id; (void)queue_id; (void)pkts; (void)n; return 0;
}
const uint8_t* kb_rte_pktmbuf_mtod(const struct rte_mbuf* m) { (void)m; return NULL; }
uint16_t kb_rte_pktmbuf_data_len(const struct rte_mbuf* m) { (void)m; return 0; }
uint32_t kb_rte_pktmbuf_pkt_len(const struct rte_mbuf* m) { (void)m; return 0; }
void kb_rte_pktmbuf_free_bulk(struct rte_mbuf** mbufs, unsigned count) { (void)mbufs; (void)count; }
struct rte_ring* kb_rte_ring_create(const char* name, unsigned count, int socket_id, unsigned flags) {
    (void)name; (void)count; (void)socket_id; (void)flags; return NULL;
}
void kb_rte_ring_free(struct rte_ring* r) { (void)r; }
unsigned kb_rte_ring_enqueue_burst(struct rte_ring* r, void* const* objs, unsigned n, unsigned* free_space) {
    (void)r; (void)objs; if (free_space) *free_space = 0; return 0;
}
unsigned kb_rte_ring_dequeue_burst(struct rte_ring* r, void** objs, unsigned n, unsigned* available) {
    (void)r; (void)objs; if (available) *available = 0; return 0;
}
