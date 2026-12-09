/*
 * pcie_card.h -- pcie.library's view of the pcibridge card: the
 * register file is exactly the one m68k/prometheus-library/
 * pcibridge_card.h names (docs/pcibridge-protocol.md, VERSION 2), so
 * this header only adds the pcie personality's AUTOCONFIG product
 * (docs/pcie-library.md section 9) and pulls the shared one in.
 */
#ifndef PCIE_CARD_H
#define PCIE_CARD_H

#include "pcibridge_card.h"

/* The pcibridge's second AUTOCONFIG identity. PCIBRIDGE_PRODUCT (6) is
 * prometheus.library's card; a pcie.library that found product 6 would
 * be driving the wrong personality, so it never looks for it. */
#define PCIE_PRODUCT 7

#endif
