/*
 * setjmp/longjmp for the windowed Xtensa ABI, in place of newlib's.
 *
 * Newlib's setjmp spills the register windows with `syscall` (a2 = 0), which
 * expects an operating system to handle the trap; esp-hal panics on it. This
 * is newlib's code (newlib/libc/machine/xtensa/setjmp.S) with that one trap
 * replaced by libgcc's __xtensa_libgcc_window_spill, which spills by nested
 * calls instead. Newlib's object defines both functions, so both are here.
 *
 * jmp_buf: [0..15] the caller's a0-a3, [16..47] its extra registers (call8 or
 * call12), [48..63] the caller's caller's a0-a3 save area, [64] return address.
 */

	.text
	.align	4
	.global	setjmp
	.type	setjmp, @function
setjmp:
	entry	sp, 16
	/* Spill every window but this one. call4 leaves a0-a3 (and the
	   jmp_buf in a2) alone; it needs no extra save area in this frame. */
	movi	a4, __xtensa_libgcc_window_spill
	callx4	a4

	/* The caller's a0-a3, from below our stack pointer. */
	addi	a5, sp, -16
	l32i.n	a3, a5, 0
	l32i.n	a4, a5, 4
	s32i.n	a3, a2, 0
	s32i.n	a4, a2, 4
	l32i.n	a3, a5, 8
	l32i.n	a4, a5, 12
	s32i.n	a3, a2, 8
	s32i.n	a4, a2, 12

	/* The caller's extra registers, if it was called with call8/call12. */
	extui	a3, a0, 30, 2
	blti	a3, 2, .Lsaved
	l32i	a7, sp, 4
	slli	a4, a3, 4
	sub	a5, a7, a4
	addi	a6, a2, 16
	addi	a7, a7, -16
.Lsave_loop:
	l32i.n	a3, a5, 0
	l32i.n	a4, a5, 4
	s32i.n	a3, a6, 0
	s32i.n	a4, a6, 4
	l32i.n	a3, a5, 8
	l32i.n	a4, a5, 12
	s32i.n	a3, a6, 8
	s32i.n	a4, a6, 12
	addi	a5, a5, 16
	addi	a6, a6, 16
	blt	a5, a7, .Lsave_loop
.Lsaved:
	/* This frame's own save area, and the return address. */
	l32i.n	a3, sp, 0
	l32i.n	a4, sp, 4
	s32i.n	a3, a2, 48
	s32i.n	a4, a2, 52
	l32i.n	a3, sp, 8
	l32i.n	a4, sp, 12
	s32i.n	a3, a2, 56
	s32i.n	a4, a2, 60
	s32i	a0, a2, 64
	movi.n	a2, 0
	retw.n
	.size	setjmp, . - setjmp

	.align	4
	.global	longjmp
	.type	longjmp, @function
longjmp:
	entry	sp, 16
	/* Drop every live window but this one: the frames between here and
	   setjmp's caller are abandoned, and the rest reload from the stack. */
	rsr	a5, WINDOWBASE
	movi.n	a4, 1
	ssl	a5
	sll	a4, a4
	wsr	a4, WINDOWSTART
	rsync

	l32i	a0, a2, 64
	addi	a7, sp, -16
	l32i.n	a4, a2, 0
	l32i.n	a5, a2, 4
	s32i.n	a4, a7, 0
	s32i.n	a5, a7, 4
	l32i.n	a4, a2, 8
	l32i.n	a5, a2, 12
	s32i.n	a4, a7, 8
	s32i.n	a5, a7, 12

	extui	a7, a0, 30, 2
	blti	a7, 2, .Lrestored
	l32i.n	a8, a2, 52
	slli	a4, a7, 4
	sub	a6, a8, a4
	addi	a5, a2, 16
	addi	a8, a8, -16
.Lrestore_loop:
	l32i.n	a7, a5, 0
	l32i.n	a4, a5, 4
	s32i.n	a7, a6, 0
	s32i.n	a4, a6, 4
	l32i.n	a7, a5, 8
	l32i.n	a4, a5, 12
	s32i.n	a7, a6, 8
	s32i	a4, a6, 12
	addi	a5, a5, 16
	addi	a6, a6, 16
	blt	a6, a8, .Lrestore_loop
.Lrestored:
	l32i.n	a7, a2, 4
	addi	a7, a7, -16
	l32i.n	a4, a2, 48
	l32i.n	a5, a2, 52
	s32i.n	a4, a7, 0
	s32i.n	a5, a7, 4
	l32i.n	a4, a2, 56
	l32i.n	a5, a2, 60
	s32i.n	a4, a7, 8
	s32i.n	a5, a7, 12
	/* setjmp returns the value, or 1 for 0. */
	movi.n	a2, 1
	movnez	a2, a3, a3
	retw.n
	.size	longjmp, . - longjmp
