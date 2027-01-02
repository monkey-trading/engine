// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {TimelockController} from "@openzeppelin-contracts/governance/TimelockController.sol";

import {MonkeyToken} from "./MonkeyToken.sol";
import {StateTree} from "./StateTree.sol";
import {Vault} from "./Vault.sol";

/// @title MonkeyMinter
/// @notice MONKEY's only minter, for good: it deploys the token, and mints to an account what its
/// cumulative emission entitlement, proven against a root of the vault it follows, adds to what it
/// was already minted. One record of what each account was minted spans every vault it has
/// followed, so a later vault's log, which carries each account's entitlement, mints only the rest.
/// @notice It never mints past the emissions the engine's schedule has released by the block's time
/// (`released`), so a false root can redirect only emissions released and not yet minted.
/// @notice The timelock chooses the vault. It can move minting to another vault only while the current
/// vault has no signer. A retirement by the guardian or by a strike leaves the vault with no signer.
/// Once minting has moved, no root of the old vault can be used to claim.
/// @dev Not upgradeable, and no pause stops a claim: the vault decides which of its roots claim
/// (`Vault.claimRoot`), and this contract mints only what the root proves beyond the record, within
/// what is released.
contract MonkeyMinter {
    /// @notice The length of an emission period in seconds, ten minutes, as the engine counts it.
    uint256 public constant PERIOD_SECONDS = 600;

    /// @notice Emission periods between halvings, as the engine counts them.
    uint256 public constant PERIODS_PER_HALVING = 26_280;

    /// @notice The largest initial period budget the engine accepts: the one whose nominal maximum
    /// supply fits a `uint128`.
    uint256 public constant MAX_PERIOD_BUDGET = type(uint128).max / (2 * PERIODS_PER_HALVING);

    /// @notice The latest emissions start the engine accepts, in seconds: its latest stamp,
    /// 9999-12-31T23:59:59Z.
    uint256 public constant MAX_EMISSIONS_START = 253_402_300_799;

    /// @notice The first byte of an emission entitlement leaf's key in the engine's state tree.
    uint8 private constant ENTITLEMENT_LEAF = 8;

    /// @notice The deployment's timelock, which alone names the vault.
    TimelockController public immutable governance;

    /// @notice MONKEY, which this contract alone mints, capped at the schedule's nominal maximum supply.
    MonkeyToken public immutable monkey;

    /// @notice The engine's initial emission period budget in MONKEY base units, which halves every
    /// `PERIODS_PER_HALVING` periods.
    uint256 public immutable periodBudget;

    /// @notice When the engine's emission period 0 starts, in seconds since the Unix epoch: its
    /// schedule's start.
    uint256 public immutable emissionsStart;

    /// @notice The vault whose checkpoint roots mint; zero until the timelock names one.
    Vault public vault;

    /// @notice MONKEY base units minted to each account so far, across every vault followed.
    mapping(address account => uint256 claimed) public emissionsClaimed;

    /// @notice MONKEY base units minted so far, to every account across every vault followed: the sum of
    /// `emissionsClaimed`, never above what is `released` by the block it last grew in.
    uint256 public totalClaimed;

    /// @notice The timelock moved minting from `previous`, zero for the first, to `next`.
    event VaultSet(address indexed previous, address indexed next);

    /// @notice `amount` MONKEY base units minted to `account`, bringing its total to `entitled`, the
    /// entitlement checkpoint `seq` of the vault followed proves.
    event EmissionsClaimed(address indexed account, uint256 amount, uint256 entitled, uint64 seq);

    error InvalidGovernance();
    error UnauthorizedGovernance();
    error InvalidPeriodBudget(uint256 periodBudget);
    error InvalidEmissionsStart(uint256 emissionsStart);
    error InvalidVault();
    error SignerLive(address signer);
    error VaultNotSet();
    error InvalidEntitlementProof();
    error NothingToClaim(uint256 entitled, uint256 claimed);
    error PastReleased(uint256 amount, uint256 minted, uint256 released);

    /// @param governance_ The deployment's timelock.
    /// @param periodBudget_ The engine's initial emission period budget in MONKEY base units, which
    /// sets the token's cap at `2 * PERIODS_PER_HALVING * periodBudget_`.
    /// @param emissionsStart_ The engine's emission schedule's start, in seconds since the Unix epoch.
    constructor(TimelockController governance_, uint256 periodBudget_, uint256 emissionsStart_) {
        if (address(governance_).code.length == 0 || governance_.getMinDelay() == 0) revert InvalidGovernance();
        if (periodBudget_ == 0 || periodBudget_ > MAX_PERIOD_BUDGET) revert InvalidPeriodBudget(periodBudget_);
        if (emissionsStart_ > MAX_EMISSIONS_START) revert InvalidEmissionsStart(emissionsStart_);
        governance = governance_;
        periodBudget = periodBudget_;
        emissionsStart = emissionsStart_;
        monkey = new MonkeyToken(2 * PERIODS_PER_HALVING * periodBudget_);
    }

    /// @notice Names the vault whose roots mint: a vault under this timelock, which answers
    /// `checkpointSigner()` as every later move reads it. The first needs no other condition; a later
    /// one only once the current vault's signer is retired (`checkpointSigner` zero), so no root of it
    /// claims.
    function setVault(Vault next) external {
        if (msg.sender != address(governance)) revert UnauthorizedGovernance();
        if (address(next).code.length == 0 || next.governance() != governance) revert InvalidVault();
        next.checkpointSigner();
        Vault previous = vault;
        if (address(previous) != address(0)) {
            address signer = previous.checkpointSigner();
            if (signer != address(0)) revert SignerLive(signer);
        }
        vault = next;
        emit VaultSet(address(previous), address(next));
    }

    /// @notice The MONKEY base units the engine's schedule has released by `timestamp`: the budget of
    /// every period ended by then, each the initial budget halved, rounded down, once for each whole
    /// `PERIODS_PER_HALVING` periods before it. The engine allocates a period's budget, or cancels it,
    /// once the period ends, so every entitlement it proves is within what it released.
    /// @dev One step per halving the time spans, fewer than 128 before the budget reaches zero, and
    /// the total stays below the token's cap.
    function released(uint256 timestamp) public view returns (uint256 total) {
        if (timestamp < emissionsStart) return 0;
        uint256 periods = (timestamp - emissionsStart) / PERIOD_SECONDS;
        // Each step adds at most `MAX_PERIOD_BUDGET * PERIODS_PER_HALVING` and takes `counted` from
        // `periods`, and the steps' sum is below the token's cap, so none overflows.
        unchecked {
            for (uint256 budget = periodBudget; periods != 0 && budget != 0; budget >>= 1) {
                uint256 counted = periods < PERIODS_PER_HALVING ? periods : PERIODS_PER_HALVING;
                total += budget * counted;
                periods -= counted;
            }
        }
    }

    /// @notice Mints to `account` the MONKEY its cumulative entitlement `entitled` adds to what it
    /// was already minted, once `siblings` prove that entitlement against the root of the followed
    /// vault's checkpoint `checkpointSeq` (`Vault.claimRoot`), and only while the MONKEY minted stays
    /// within what the schedule has released by the block's time. Anyone may relay a claim; the tokens
    /// always go to `account`.
    /// @dev The records move before the mint, and the token makes no call out. `totalClaimed` is never
    /// above `released` at the block it last grew in, which no later block's lowers.
    /// @return amount The base units minted.
    function claimEmissions(address account, uint256 entitled, uint64 checkpointSeq, bytes32[] calldata siblings)
        external
        returns (uint256 amount)
    {
        Vault followed = vault;
        if (address(followed) == address(0)) revert VaultNotSet();
        bytes32 root = followed.claimRoot(checkpointSeq);
        bytes32 key = keccak256(abi.encodePacked(ENTITLEMENT_LEAF, account));
        if (!StateTree.proves(root, key, keccak256(abi.encode(entitled)), siblings)) revert InvalidEntitlementProof();
        uint256 claimed = emissionsClaimed[account];
        if (entitled <= claimed) revert NothingToClaim(entitled, claimed);
        amount = entitled - claimed;
        uint256 minted = totalClaimed;
        uint256 releasedNow = released(block.timestamp);
        if (amount > releasedNow - minted) revert PastReleased(amount, minted, releasedNow);
        emissionsClaimed[account] = entitled;
        totalClaimed = minted + amount;
        emit EmissionsClaimed(account, amount, entitled, checkpointSeq);
        monkey.mint(account, amount);
    }
}
