// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.36;

import {IERC20} from "@openzeppelin-contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin-contracts/token/ERC20/utils/SafeERC20.sol";

import {BondBurn} from "./BondBurn.sol";
import {BondHolds} from "./BondHolds.sol";
import {LogHeads} from "./LogHeads.sol";
import {OperatorRegistry} from "./OperatorRegistry.sol";
import {OperatorSchedule} from "./OperatorSchedule.sol";
import {Staking} from "./Staking.sol";
import {Vault} from "./Vault.sol";

/// @title StrikeReward
/// @notice What a dispute contract's strike of a signer epoch pays and asks for, shared by `FaultProof` and
/// `InputProof`.
/// @notice A strike that names a member pays once per epoch and contract. The epoch's first such proof from a recipient
/// committed to it in an earlier block (`commit`) slashes the member's whole self-bond into this contract, through
/// `Staking.slashBond`. This contract holds `bondBurnBps` of the bond for the member's appeal (`BondHolds`) and keeps
/// the rest as the epoch's reward. The held share is burned unless MONKEY stakers uphold the appeal (`BondAppeal`). A
/// later proof naming that member takes the reward over when its commitment is earlier. It can do so until the vault's
/// challenge window has passed since the first proof. From then, `settle` pays the reward to the recipient of the
/// earliest commitment. A member that commits to a proof against itself therefore wins back only the part of its bond
/// that is not held.
/// @notice A member is named by the turn and position a proof's artefacts sign, only while that assignment held office
/// under the epoch (`LogHeads.boundUnder`). A strike that paused the vault then asks the schedule to promote, keeping
/// `PROMOTION_GAS` for it.
/// @dev Not upgradeable. The vault reference is immutable; the schedule and the staking contract are those the
/// vault's registry names when a proof is submitted.
abstract contract StrikeReward is BondHolds {
    /// @notice The gas that a strike keeps for the promotion that it asks for after it paused the vault. The promotion
    /// scans a turn's positions. At the member limit, it takes about 8.9M gas. That figure has the promotion read every
    /// member in full before the one it promotes. It also has every member's standby key at the deepest vouch chain
    /// (`StandbyLineage.MAX_DEPTH`). The reserve leaves room to spare, so a caller's gas estimate cannot let the strike
    /// land with its promotion starved. A watcher's strike adds the reserve to its gas estimate, which already holds
    /// the reserve. A much larger reserve would therefore take that strike's gas limit past a 30M block.
    uint256 public constant PROMOTION_GAS = 10_000_000;

    /// @notice The vault whose signer history, checkpoints and registry the proofs are checked against.
    Vault public immutable vault;
    /// @notice The share of each slashed self-bond that is held for the member's appeal and burned unless the appeal
    /// is upheld, in basis points, from 1 to 9,999.
    uint16 public immutable bondBurnBps;

    /// @notice Signer epoch `epoch`'s reward. `amount` of `token` is what is left of the self-bond that the epoch's
    /// first paying proof slashed from `member`, after `bondBurnBps` of it is held. `settle` pays it to `recipient`
    /// from `settlesAt`, in seconds. `recipient`'s commitment was made in block `committedAt`. It is the earliest
    /// commitment among the paying proofs that identify `member` and were submitted so far.
    struct Reward {
        address recipient;
        uint64 committedAt;
        address member;
        uint64 settlesAt;
        IERC20 token;
        uint256 amount;
    }

    /// @notice The block each commitment was first made in (`commit`), zero for one never made.
    mapping(bytes32 commitment => uint256 blockNumber) public commitments;
    /// @notice Each signer epoch's reward, all zero while no proof of the epoch has paid.
    mapping(uint64 epoch => Reward) public rewards;
    /// @notice Whether signer epoch `epoch`'s reward has been paid out (`settle`).
    mapping(uint64 epoch => bool) public paid;

    /// @notice `commitment` was first made in block `blockNumber`.
    event ProofCommitted(bytes32 indexed commitment, uint256 blockNumber);
    /// @notice Signer epoch `epoch`'s reward, `amount` MONKEY, was paid to `recipient`.
    event RewardPaid(uint64 indexed epoch, address indexed recipient, uint256 amount);

    /// @notice A strike that paused the vault had less than `PROMOTION_GAS` left for its promotion.
    error PromotionGasShort(uint256 left);
    /// @notice No proof of signer epoch `epoch` has paid.
    error NoReward(uint64 epoch);
    /// @notice Signer epoch `epoch`'s reward has been paid out.
    error AlreadyPaid(uint64 epoch);
    /// @notice Signer epoch `epoch`'s reward pays from `settlesAt`.
    error RewardOpen(uint64 epoch, uint256 settlesAt);

    /// @param vault_ The vault the proofs are checked against.
    /// @param bondBurnBps_ The share of each slashed self-bond to hold for the member's appeal, in basis points, from
    /// 1 to 9,999.
    constructor(Vault vault_, uint16 bondBurnBps_) {
        vault = vault_;
        bondBurnBps = BondBurn.check(bondBurnBps_);
    }

    /// @notice Commits to a proof and the recipient its payment goes to, as the inheriting contract's commitment
    /// views derive it: a hash that names no part of the proof, so the commit shows nothing a copier could prove. Only
    /// a commitment's first block counts; a proof from a later block may make its recipient the epoch's.
    function commit(bytes32 commitment) external {
        if (commitments[commitment] != 0) return;
        commitments[commitment] = block.number;
        emit ProofCommitted(commitment, block.number);
    }

    /// @notice Pays signer epoch `epoch`'s reward to its recipient, once its `settlesAt` has passed. Anyone may call.
    /// @dev Reverts `NoReward` while no proof of the epoch has paid, `AlreadyPaid` once it has been paid out and
    /// `RewardOpen` before `settlesAt`.
    function settle(uint64 epoch) external returns (address recipient, uint256 amount) {
        Reward memory reward = rewards[epoch];
        if (reward.recipient == address(0)) revert NoReward(epoch);
        if (paid[epoch]) revert AlreadyPaid(epoch);
        if (block.timestamp < reward.settlesAt) revert RewardOpen(epoch, reward.settlesAt);
        paid[epoch] = true;
        (recipient, amount) = (reward.recipient, reward.amount);
        if (amount != 0) SafeERC20.safeTransfer(reward.token, recipient, amount);
        emit RewardPaid(epoch, recipient, amount);
    }

    /// @dev Claims signer epoch `epoch`'s reward for `recipient`, whose commitment to this proof naming `member` was
    /// made in block `at`. The first claim slashes `member`'s whole self-bond into this contract through the staking
    /// contract the vault's registry names. This contract holds `bondBurnBps` of the bond for the member's appeal. It
    /// holds the rest as the reward until the vault's challenge window has passed. A slash that fails claims nothing.
    /// A later claim naming the same member takes the reward over while its commitment is earlier and that time has not
    /// come. Returns the recipient the claim made the reward's, zero for none, and what it slashed.
    function _claimReward(uint64 epoch, address member, address recipient, uint256 at)
        internal
        returns (address, uint256)
    {
        Reward storage reward = rewards[epoch];
        if (reward.recipient == address(0)) {
            Staking staking = vault.registry().staking();
            try staking.slashBond(member, type(uint256).max, address(this)) returns (uint256 amount) {
                IERC20 token = staking.monkey();
                uint256 rest = _hold(member, epoch, amount, bondBurnBps);
                uint64 settlesAt = uint64(block.timestamp) + vault.checkpointStore().challengeWindow();
                rewards[epoch] = Reward(recipient, uint64(at), member, settlesAt, token, rest);
                return (recipient, amount);
            } catch {
                return (address(0), 0);
            }
        }
        if (member != reward.member || at >= reward.committedAt || block.timestamp >= reward.settlesAt) {
            return (address(0), 0);
        }
        (reward.recipient, reward.committedAt) = (recipient, uint64(at));
        return (recipient, 0);
    }

    /// @dev After a strike that `paused` the vault, asks the schedule the vault's registry names to promote, as such a
    /// strike lets it at once; a refusal leaves it to a later call. Reverts `PromotionGasShort` unless `PROMOTION_GAS`
    /// is left for it.
    function _promoteIfPaused(bool paused) internal {
        if (!paused) return;
        if (gasleft() < PROMOTION_GAS) revert PromotionGasShort(gasleft());
        OperatorRegistry registry = vault.registry();
        if (address(registry) == address(0)) return;
        OperatorSchedule schedule = registry.schedule();
        if (address(schedule) == address(0)) return;
        try schedule.promote() {} catch {}
    }

    /// @dev The schedule the vault's registry names and its log heads, while those log heads follow this vault, whose
    /// epochs the proofs number; zeros otherwise, and with no registry or schedule.
    function _schedule() internal view returns (OperatorSchedule schedule, LogHeads heads) {
        OperatorRegistry registry = vault.registry();
        if (address(registry) == address(0)) return (schedule, heads);
        schedule = registry.schedule();
        if (address(schedule) == address(0)) return (schedule, heads);
        heads = schedule.logHeads();
        if (address(heads.vault()) != address(vault)) return (OperatorSchedule(address(0)), LogHeads(address(0)));
    }

    /// @dev The member of `schedule`'s assignment at `turn` and `position`, once it held office under `epoch`; zero
    /// otherwise. Its first revision names the member, whatever release later revisions moved it to.
    function _assignee(OperatorSchedule schedule, LogHeads heads, uint64 epoch, uint64 turn, uint16 position)
        internal
        view
        returns (address)
    {
        (address candidate,) = schedule.revisionOf(turn, position, 0);
        if (candidate == address(0) || !heads.boundUnder(turn, position, epoch)) return address(0);
        return candidate;
    }

    /// @dev Returns whether the vault names `caller` as a dispute contract.
    function _isDisputeContract(address caller) internal view override returns (bool) {
        return vault.isDisputeContract(caller);
    }

    /// @dev Returns the MONKEY token the vault's registry's staking contract holds.
    function _holdToken() internal view override returns (IERC20) {
        return vault.registry().staking().monkey();
    }
}
