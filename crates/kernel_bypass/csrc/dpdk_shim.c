#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include <rte_eal.h>
#include <rte_ethdev.h>
#include <rte_mbuf.h>
#include <rte_mempool.h>
#include <rte_ring.h>

_Static_assert(sizeof(struct rte_mbuf) >= 64, "rte_mbuf must span at least one cache line");
_Static_assert(RTE_CACHE_LINE_SIZE == 64, "workspace assumes 64-byte cache lines");

int kb_rte_eal_init(int argc, char **argv) {
   return rte_eal_init(argc, argv);
}

int kb_rte_eal_cleanup(void) {
   return rte_eal_cleanup();
}

struct rte_mempool *kb_rte_pktmbuf_pool_create(
   const char *name,
   unsigned int n,
   unsigned int cache_size,
   uint16_t priv_size,
   uint16_t data_room_size,
   int socket_id) {
   return rte_pktmbuf_pool_create(name, n, cache_size, priv_size, data_room_size, socket_id);
}

void kb_rte_mempool_free(struct rte_mempool *mp) {
  rte_mempool_free(mp);
}

int kb_rte_eth_dev_socket_id(uint16_t port_id) {
   return rte_eth_dev_socket_id(port_id);
}

int kb_rte_eth_dev_configure_rx(
   uint16_t port_id,
   uint16_t nb_rx_q,
   uint16_t nb_tx_q,
   uint8_t enable_rss) {
   struct rte_eth_conf port_conf;
   memset(&port_conf, 0, sizeof(port_conf));
    if (enable_rss && nb_rx_q > 1) {
        port_conf.rxmode.mq_mode = RTE_ETH_MQ_RX_RSS;
        port_conf.rx_adv_conf.rss_conf.rss_hf = RTE_ETH_RSS_IP | RTE_ETH_RSS_UDP;
    }

    return rte_eth_dev_configure(port_id, nb_rx_q, nb_tx_q, &port_conf);
}

int kb_rte_eth_rx_queue_setup(
   uint16_t port_id,
   uint16_t rx_queue_id,
   uint16_t nb_rx_desc,
   unsigned int socket_id,
   struct rte_mempool *mp) {
   return rte_eth_rx_queue_setup(port_id, rx_queue_id, nb_rx_desc, socket_id, NULL, mp);
}

int kb_rte_eth_dev_start(uint16_t port_id) {
   return rte_eth_dev_start(port_id);
}

int kb_rte_eth_dev_stop(uint16_t port_id) {
   return rte_eth_dev_stop(port_id);
}

int kb_rte_eth_promiscuous_enable(uint16_t port_id) {
   return rte_eth_promiscuous_enable(port_id);
}

uint16_t kb_rte_eth_rx_burst(
   uint16_t port_id,
   uint16_t queue_id,
   struct rte_mbuf **rx_pkts,
   uint16_t nb_pkts) {
   return rte_eth_rx_burst(port_id, queue_id, rx_pkts, nb_pkts);
}

uint16_t kb_rte_eth_tx_burst(
   uint16_t port_id,
   uint16_t queue_id,
   struct rte_mbuf **tx_pkts,
   uint16_t nb_pkts) {
   return rte_eth_tx_burst(port_id, queue_id, tx_pkts, nb_pkts);
}

const uint8_t *kb_rte_pktmbuf_mtod(const struct rte_mbuf *m) {
  return rte_pktmbuf_mtod(m, const uint8_t *);
}

uint16_t kb_rte_pktmbuf_data_len(const struct rte_mbuf *m) {
   return rte_pktmbuf_data_len(m);
}
uint32_t kb_rte_pktmbuf_pkt_len(const struct rte_mbuf *m) {
   return rte_pktmbuf_pkt_len(m);
}

void kb_rte_pktmbuf_free_bulk(struct rte_mbuf **mbufs, unsigned int count) {
  rte_pktmbuf_free_bulk(mbufs, count);
}

struct rte_ring *kb_rte_ring_create(
   const char *name,
   unsigned int count,
   int socket_id,
   unsigned int flags) {
   return rte_ring_create(name, count, socket_id, flags);
}

void kb_rte_ring_free(struct rte_ring *r) {
  rte_ring_free(r);
}

unsigned int kb_rte_ring_enqueue_burst(
  struct rte_ring *r,
  void *const *obj_table,
  unsigned int n,
  unsigned int *free_space) {
  return rte_ring_enqueue_burst(r, obj_table, n, free_space);
}

unsigned int kb_rte_ring_dequeue_burst(
  struct rte_ring *r,
  void **obj_table,
  unsigned int n,
  unsigned int *available) {
  return rte_ring_dequeue_burst(r, obj_table, n, available);
}
