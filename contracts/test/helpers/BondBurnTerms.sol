// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

// The share of each slashed self-bond that most tests' dispute contracts hold for an appeal, or burn at once, in basis
// points. It is the launch value, half. The payout tests at another share use `OTHER_BOND_BURN_BPS`.
uint16 constant BOND_BURN_BPS = 5_000;

// A share other than the launch half, in basis points. It is a quarter. A payout test at this share fails when a
// contract holds or burns a fixed half instead of the share it was deployed with.
uint16 constant OTHER_BOND_BURN_BPS = 2_500;
