/* SPDX-License-Identifier: MIT
 * Copyright (c) 2026 Simon Dick
 *
 * Stands in for emu68-common's timing.h, which reads the Raspberry Pi's system timer at a
 * fixed address. Same four functions, on the E clock of timer.device, which every Amiga has.
 * Written from what the callers need: microseconds that wrap at 32 bits, readable from
 * interrupts and before anything is opened. No data of its own, so the module stays ROM-able. */
#ifndef _TIMING_H
#define _TIMING_H

#include <types.h>
#include <byteorder.h>
#include <errors.h>

static inline u32 get_time(void)
{
	struct { u32 high, low; } ticks;
	register u8 *sys asm("a6") = *(u8 *volatile *)4;
	register const char *name asm("a1") = "timer.device";
	register void *list asm("a0") = sys + 350; /* ExecBase.DeviceList */
	register u32 result asm("d0");

	asm volatile("jsr -276(%%a6)" /* FindName() */
	             : "=r"(result), "+a"(list), "+a"(name) : "a"(sys) : "d1", "cc", "memory");
	sys = (u8 *)result;
	list = &ticks;
	asm volatile("jsr -60(%%a6)" /* ReadEClock(): ticks a second */
	             : "=r"(result), "+a"(list) : "a"(sys) : "d1", "a1", "cc", "memory");

	/* seconds * 1000000 + rest * 1000000 / rate, which wraps where a 32-bit counter would */
	u32 rate = result, rest = ticks.high, seconds = ticks.low, high, low;
	asm("divu.l %2,%0:%1" : "+d"(rest), "+d"(seconds) : "d"(rate) : "cc");
	low = rest;
	asm("mulu.l %2,%0:%1" : "=&d"(high), "+d"(low) : "d"(1000000UL) : "cc");
	asm("divu.l %2,%0:%1" : "+d"(high), "+d"(low) : "d"(rate) : "cc");
	return seconds * 1000000UL + low;
}

static inline void delay_us(u32 us)
{
	u32 start = get_time();

	while (get_time() - start < us)
		;
}

static inline void delay_ms(u32 ms)
{
	delay_us(ms * 1000U);
}

static inline BOOL time_deadline_passed(u32 now, u32 deadline)
{
	return (s32)(deadline - now) < 0;
}

#endif
