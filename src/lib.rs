//! # msg_status_effect
//!
//! A generic status effect system for Bevy games with configurable scaling.
//!
//! This crate provides a type-safe, observer-driven architecture for applying
//! effects to game entities with support for diminishing/increasing returns.
//!
//! ## Key Features
//!
//! - **Type-Safe**: Effect types are statically linked to their target components
//! - **Configurable Scaling**: Per-component power scaling for game balance
//! - **Observer-Based**: Uses Bevy's observer system for efficient dispatch
//! - **Organized Observers**: `status_effect_observer!` macro organizes observers in entity hierarchy
//!
//! ## Quick Start
//!
//! ```rust
//! use bevy::prelude::*;
//! use msg_status_effect::prelude::*;
//!
//! // Define a component that will receive effects (must implement Default)
//! #[derive(Component, Reflect, Default)]
//! pub struct Speed(pub f32);
//!
//! // Define an effect type
//! #[derive(Event, Reflect, Clone, Copy)]
//! pub struct SpeedModifier(pub ValueModifier);
//!
//! // Implement the applicator trait
//! impl StatusEffectApplicator<Speed> for SpeedModifier {
//!     fn modifier(&self) -> ValueModifier { self.0 }
//!     fn apply(&self, component: &mut Speed, power: f32) {
//!         component.0 = self.0.apply_scaled(component.0, power);
//!     }
//!
//!     fn map_modifiers(
//!         &self,
//!         component: &Speed,
//!         mut f: impl FnMut(ValueModifier, f32) -> ValueModifier,
//!     ) -> Self {
//!         Self(f(self.0, component.0))
//!     }
//! }
//!
//! // Register in your plugin
//! fn plugin(app: &mut App) {
//!     app.add_plugins(StatusEffectPlugin::<Speed, SpeedModifier>::new(
//!         StatusEffectApplication::sqrt()
//!     ));
//! }
//!
//! // Apply effects in a system (example usage)
//! fn apply_speed_boost(mut commands: Commands, entity: Entity) {
//!     commands.trigger(ApplyStatusEffect {
//!         effect: SpeedModifier(ValueModifier::Percent(50.0)),
//!         entity,
//!     });
//! }
//! ```

use std::marker::PhantomData;

use bevy::ecs::component::Mutable;
use bevy::ecs::observer::On;
use bevy::prelude::*;
use bevy::reflect::Reflectable;
use serde::{Deserialize, Serialize};

pub mod timed;

pub mod prelude {
    pub use bevy::ecs::observer::On;
    pub use bevy_enum_event::EnumEvent;

    pub use crate::{
        AppliedSet, AppliedSets, ApplySourcedStatusEffect, ApplyStatusEffect, MutableComponent,
        RemoveSourcedStatusEffect, SetSource, SourcedStatusEffectPlugin, StatusEffectApplication,
        StatusEffectApplicator, StatusEffectPlugin, Unset, ValueModifier, scaling,
        status_effect_observer,
        timed::{
            DurationModifier, DurationModifierPlugin, ReleaseCondition, StatusHold, StatusReleased,
            TimedStatus, TimedStatusPlugin, TimerStatusEffect, release_hold, tick_timed_status,
        },
    };
}

/// Power scaling presets for common use cases.
///
/// Power controls how multiple effects combine:
/// - `power = 1.0` (LINEAR): Standard addition/multiplication
/// - `power = 0.5` (SQRT): Diminishing returns
/// - `power = 1/3` (CUBE_ROOT): Strong diminishing returns
/// - `power = 2.0` (SQUARE): Increasing returns
pub mod scaling {
    /// Linear scaling (no diminishing returns)
    pub const LINEAR: f32 = 1.0;

    /// Square root scaling (moderate diminishing returns)
    pub const SQRT: f32 = 0.5;

    /// Cube root scaling (strong diminishing returns)
    pub const CUBE_ROOT: f32 = 1.0 / 3.0;

    /// Square scaling (increasing returns)
    pub const SQUARE: f32 = 2.0;

    /// Cube scaling (strong increasing returns)
    pub const CUBE: f32 = 3.0;
}

/// Modifier for numeric values: flat, percentage-based, or an absolute target.
///
/// Unlike percentage-as-decimal systems, this uses percentage points directly:
/// - `Val(10.0)` adds 10 to the value
/// - `Percent(50.0)` means +50% = 1.5x multiplier
/// - `Percent(-10.0)` means -10% = 0.9x multiplier
/// - `Set(5.0)` sets the value to 5, whatever it was
///
/// # Scaling
///
/// The [`apply_scaled`](Self::apply_scaled) method allows configuring how values combine:
/// - Linear (power=1.0): Standard addition/multiplication
/// - Square root (power=0.5): Diminishing returns
/// - Cube root (power=1/3): Strong diminishing returns
///
/// # Examples
///
/// ```rust
/// use msg_status_effect::ValueModifier;
///
/// // Linear scaling
/// let modifier = ValueModifier::Val(10.0);
/// assert_eq!(modifier.apply_scaled(100.0, 1.0), 110.0);
///
/// // Percentage with sqrt scaling
/// let modifier = ValueModifier::Percent(50.0);
/// let result = modifier.apply_scaled(100.0, 0.5);
/// // 100 * 1.5^0.5 = ~122.47
/// assert!((result - 122.47).abs() < 0.1);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Reflect)]
#[reflect(Debug, PartialEq)]
pub enum ValueModifier {
    /// Flat additive value (e.g., +10 speed)
    Val(f32),
    /// Percentage change in points (e.g., 50 = +50% = 1.5x, -10 = -10% = 0.9x)
    Percent(f32),
    /// Absolute target value in the unit of `Val` (e.g., `Set(5.0)` makes the value 5).
    ///
    /// Power scaling does not apply. Applied through [`ApplySourcedStatusEffect`], the change it
    /// makes is recorded so [`RemoveSourcedStatusEffect`] can revert it.
    Set(f32),
}

impl ValueModifier {
    /// Creates a flat value modifier.
    #[inline]
    #[must_use]
    pub const fn flat(value: f32) -> Self {
        Self::Val(value)
    }

    /// Creates a percentage modifier from percentage points.
    ///
    /// # Arguments
    /// * `percent` - The percentage in points (e.g., 50.0 for +50%)
    #[inline]
    #[must_use]
    pub const fn percent(percent: f32) -> Self {
        Self::Percent(percent)
    }

    /// Creates a modifier that sets the value to `value`.
    #[inline]
    #[must_use]
    pub const fn set(value: f32) -> Self {
        Self::Set(value)
    }

    /// Apply modifier to a value with linear scaling (no diminishing returns).
    ///
    /// Equivalent to `apply_scaled(current, 1.0)`.
    #[must_use]
    pub fn apply(&self, current: f32) -> f32 {
        match self {
            Self::Val(v) => current + v,
            Self::Percent(p) => current * (1.0 + p / 100.0),
            Self::Set(v) => *v,
        }
    }

    /// Apply with power scaling for diminishing/increasing returns.
    ///
    /// # Power Parameter
    ///
    /// Controls how values combine:
    /// - `power = 1.0` (LINEAR): Standard addition/multiplication
    /// - `power = 0.5` (SQRT): Diminishing returns
    /// - `power = 1/3` (CUBE_ROOT): Strong diminishing returns
    /// - `power = 2.0` (SQUARE): Increasing returns
    ///
    /// # Formulas
    ///
    /// - **Val (addition)**: `(current^(1/p) + val^(1/p))^p`
    /// - **Val (subtraction)**: `(current^(1/p) - val^(1/p))^p` (clamped to 0)
    /// - **Percent**: `current * multiplier^p` where `multiplier = 1 + percent/100`
    /// - **Set**: the set value, regardless of `current` and `power`
    ///
    /// # Examples
    ///
    /// With SQRT scaling (p=0.5):
    /// - `Val(30)` on 40: `sqrt(40^2 + 30^2) = 50`
    /// - `Val(-30)` on 40: `sqrt(40^2 - 30^2) = ~26.46`
    /// - `Percent(50)` on 100: `100 * sqrt(1.5) = ~122.47`
    ///
    /// # Negative Current Values
    ///
    /// Game stats should be positive. Negative current values trigger a warning
    /// and are treated as positive, with the sign restored at the end.
    #[must_use]
    pub fn apply_scaled(&self, current: f32, power: f32) -> f32 {
        let grows = |magnitude: f32| -> f32 {
            match *self {
                Self::Val(v) => {
                    let inv_p = 1.0 / power;
                    let current_term = magnitude.powf(inv_p);
                    let val_term = v.abs().powf(inv_p);
                    if v >= 0.0 {
                        // Adding: (current^(1/p) + val^(1/p))^p
                        (current_term + val_term).powf(power)
                    } else {
                        // Subtracting: (current^(1/p) - val^(1/p))^p, clamped to 0
                        (current_term - val_term).max(0.0).powf(power)
                    }
                }
                Self::Percent(p) => {
                    // Convert percentage points to multiplier: 50 -> 1.5, -10 -> 0.9
                    let multiplier = (1.0 + p / 100.0).max(0.0);
                    magnitude * multiplier.powf(power)
                }
                Self::Set(v) => v,
            }
        };

        if self.is_set() {
            return grows(current);
        }
        // Game stats should be positive; warn and handle gracefully if not
        if current < 0.0 {
            warn!(
                "Negative current value {} in apply_scaled; game stats should be positive",
                current
            );
            -grows(current.abs())
        } else {
            grows(current)
        }
    }

    /// Returns the flat value if this is a Val modifier, otherwise 0.
    #[inline]
    #[must_use]
    pub fn flat_value(&self) -> f32 {
        match self {
            Self::Val(v) => *v,
            Self::Percent(_) | Self::Set(_) => 0.0,
        }
    }

    /// Returns the percent value if this is a Percent modifier, otherwise 0.
    #[inline]
    #[must_use]
    pub fn percent_value(&self) -> f32 {
        match self {
            Self::Val(_) | Self::Set(_) => 0.0,
            Self::Percent(p) => *p,
        }
    }

    /// Returns true if this is a flat value modifier.
    #[inline]
    #[must_use]
    pub fn is_flat(&self) -> bool {
        matches!(self, Self::Val(_))
    }

    /// Returns true if this is a percentage modifier.
    #[inline]
    #[must_use]
    pub fn is_percent(&self) -> bool {
        matches!(self, Self::Percent(_))
    }

    /// Returns true if this is a set modifier.
    #[inline]
    #[must_use]
    pub fn is_set(&self) -> bool {
        matches!(self, Self::Set(_))
    }

    /// Returns a new modifier with the value scaled by the given factor.
    ///
    /// A `Set` target does not scale with repetition and passes through unchanged.
    #[inline]
    #[must_use]
    pub fn scaled_by(&self, factor: f32) -> Self {
        match self {
            Self::Val(v) => Self::Val(v * factor),
            Self::Percent(p) => Self::Percent(p * factor),
            Self::Set(_) => *self,
        }
    }

    /// Returns a new modifier with a value carrying a unit scaled by `factor`.
    ///
    /// `Val` and `Set` convert; a percentage is unit-free and passes through unchanged, unlike
    /// [`scaled_by`](Self::scaled_by).
    #[inline]
    #[must_use]
    pub fn scaled_flat(&self, factor: f32) -> Self {
        match self {
            Self::Val(v) => Self::Val(v * factor),
            Self::Set(v) => Self::Set(v * factor),
            Self::Percent(_) => *self,
        }
    }

    /// Signed additive change at `power`.
    ///
    /// `Val(v)` is `v * power`; `Percent(p)` is `p` percent of `base` times `power`; `Set(v)` is
    /// `v - base`, ignoring `power`.
    #[inline]
    #[must_use]
    pub fn delta(&self, base: f32, power: f32) -> f32 {
        match self {
            Self::Val(v) => v * power,
            Self::Percent(p) => base * (p / 100.0) * power,
            Self::Set(v) => v - base,
        }
    }

    /// `current` plus [`delta`](Self::delta) measured against it, floored at zero.
    ///
    /// Additive counterpart of [`apply_scaled`](Self::apply_scaled): the change grows linearly
    /// with `power` instead of combining through a power curve.
    #[inline]
    #[must_use]
    pub fn apply_additive(&self, current: f32, power: f32) -> f32 {
        (current + self.delta(current, power)).max(0.0)
    }
}

impl Default for ValueModifier {
    fn default() -> Self {
        Self::Val(0.0)
    }
}

/// Trait alias for mutable components that can have effects applied.
pub trait MutableComponent: Component<Mutability = Mutable> {}
impl<C: Component<Mutability = Mutable>> MutableComponent for C {}

/// Configuration for how status effects are applied to a component type.
///
/// This resource controls the scaling behavior when applying effects to components.
///
/// # Examples
///
/// ```rust
/// use bevy::prelude::*;
/// use msg_status_effect::prelude::*;
///
/// #[derive(Component, Reflect)]
/// struct Health(f32);
///
/// // Linear scaling (default)
/// let config = StatusEffectApplication::<Health>::default();
/// assert!((config.power - 1.0).abs() < 0.001);
///
/// // Square root scaling for diminishing returns
/// let config = StatusEffectApplication::<Health>::sqrt();
/// assert!((config.power - 0.5).abs() < 0.001);
///
/// // Custom power scaling
/// let config = StatusEffectApplication::<Health>::with_power(0.7);
/// assert!((config.power - 0.7).abs() < 0.001);
/// ```
#[derive(Resource, Reflect)]
#[reflect(Resource)]
pub struct StatusEffectApplication<C: MutableComponent> {
    /// Power scaling for effect application
    pub power: f32,
    /// Phantom data for the component type
    #[reflect(ignore)]
    _marker: PhantomData<C>,
}

impl<C: MutableComponent> Default for StatusEffectApplication<C> {
    fn default() -> Self {
        Self {
            power: scaling::LINEAR,
            _marker: PhantomData,
        }
    }
}

impl<C: MutableComponent> StatusEffectApplication<C> {
    /// Creates a config with custom power scaling.
    #[must_use]
    pub fn with_power(power: f32) -> Self {
        Self {
            power,
            _marker: PhantomData,
        }
    }

    /// Creates a config with square root scaling (diminishing returns).
    #[must_use]
    pub fn sqrt() -> Self {
        Self::with_power(scaling::SQRT)
    }

    /// Creates a config with cube root scaling (strong diminishing returns).
    #[must_use]
    pub fn cube_root() -> Self {
        Self::with_power(scaling::CUBE_ROOT)
    }

    /// Creates a config with linear scaling (no diminishing returns).
    #[must_use]
    pub fn linear() -> Self {
        Self::with_power(scaling::LINEAR)
    }

    /// Creates a config with square scaling (increasing returns).
    #[must_use]
    pub fn square() -> Self {
        Self::with_power(scaling::SQUARE)
    }
}

/// Trait linking effect types to their target components.
///
/// Implement this trait to define how an effect modifies a specific component.
///
/// # Example
///
/// ```rust
/// use bevy::prelude::*;
/// use msg_status_effect::prelude::*;
///
/// #[derive(Component, Reflect)]
/// struct Speed(f32);
///
/// #[derive(Event, Reflect, Clone, Copy)]
/// struct SpeedModifier(ValueModifier);
///
/// impl StatusEffectApplicator<Speed> for SpeedModifier {
///     fn modifier(&self) -> ValueModifier {
///         self.0
///     }
///
///     fn apply(&self, component: &mut Speed, power: f32) {
///         component.0 = self.0.apply_scaled(component.0, power);
///     }
///
///     fn map_modifiers(
///         &self,
///         component: &Speed,
///         mut f: impl FnMut(ValueModifier, f32) -> ValueModifier,
///     ) -> Self {
///         Self(f(self.0, component.0))
///     }
/// }
///
/// // Test the implementation
/// let effect = SpeedModifier(ValueModifier::Percent(50.0));
/// let mut speed = Speed(100.0);
/// effect.apply(&mut speed, 1.0);
/// assert!((speed.0 - 150.0).abs() < 0.001);
/// ```
pub trait StatusEffectApplicator<C: MutableComponent>: Event + Clone {
    /// Get the value modifier from the effect.
    fn modifier(&self) -> ValueModifier;

    /// Apply the effect to the component with the given power scaling.
    fn apply(&self, component: &mut C, power: f32);

    /// This effect with each of its modifiers replaced by `f(modifier, current)`.
    ///
    /// `current` is the value in `component` that the modifier acts on, in the modifier's own
    /// units. Visit the modifiers in a fixed order: it is how a recorded `Set` finds its slot.
    #[must_use]
    fn map_modifiers(
        &self,
        component: &C,
        f: impl FnMut(ValueModifier, f32) -> ValueModifier,
    ) -> Self;
}

/// Generic event wrapper for applying status effects to entities.
///
/// Similar to `Enter<T>`/`Exit<T>` from bevy_fsm, this wrapper provides
/// type-safe effect application.
///
/// # Usage
///
/// ```rust
/// use bevy::prelude::*;
/// use msg_status_effect::prelude::*;
///
/// #[derive(Event, Reflect, Clone, Copy)]
/// struct SpeedModifier(ValueModifier);
///
/// // In a system, you would trigger it like this:
/// fn apply_speed_boost(mut commands: Commands, entity: Entity) {
///     commands.trigger(ApplyStatusEffect {
///         effect: SpeedModifier(ValueModifier::Percent(50.0)),
///         entity,
///     });
/// }
/// ```
#[derive(EntityEvent, Reflect, Clone, Copy)]
#[reflect(Event)]
pub struct ApplyStatusEffect<E: Event + Clone> {
    /// The effect to apply
    pub effect: E,
    /// The target entity
    pub entity: Entity,
}

/// Generic observer that handles any `ApplyStatusEffect<E>` for component C.
///
/// If the target entity doesn't have the component, it will be automatically
/// inserted with its default value before applying the effect.
fn apply_status_effect_observer<C, E>(
    on: On<ApplyStatusEffect<E>>,
    config: Res<StatusEffectApplication<C>>,
    mut q: Query<&mut C>,
    mut commands: Commands,
) where
    C: MutableComponent + Default,
    E: Event + Clone + StatusEffectApplicator<C>,
{
    let entity = on.entity;
    if let Ok(mut component) = q.get_mut(entity) {
        on.effect.apply(&mut component, config.power);
    } else if let Ok(mut entity_commands) = commands.get_spawned_entity(entity) {
        // Entity is spawned but missing component - insert default and re-trigger
        entity_commands.insert(C::default());
        commands.trigger(ApplyStatusEffect {
            effect: on.effect.clone(),
            entity,
        });
    }
    // If entity doesn't exist or isn't spawned yet, silently ignore
}

/// Plugin for registering a status effect for a specific component.
///
/// # Example
///
/// ```rust
/// use bevy::prelude::*;
/// use msg_status_effect::prelude::*;
///
/// // Define component and effect (component must implement Default)
/// #[derive(Component, Reflect, Default)]
/// struct Speed(f32);
///
/// #[derive(Event, Reflect, Clone, Copy)]
/// struct SpeedModifier(ValueModifier);
///
/// impl StatusEffectApplicator<Speed> for SpeedModifier {
///     fn modifier(&self) -> ValueModifier { self.0 }
///     fn apply(&self, component: &mut Speed, power: f32) {
///         component.0 = self.0.apply_scaled(component.0, power);
///     }
///
///     fn map_modifiers(
///         &self,
///         component: &Speed,
///         mut f: impl FnMut(ValueModifier, f32) -> ValueModifier,
///     ) -> Self {
///         Self(f(self.0, component.0))
///     }
/// }
///
/// fn plugin(app: &mut App) {
///     // Linear scaling (default)
///     app.add_plugins(StatusEffectPlugin::<Speed, SpeedModifier>::default());
///
///     // Or with square root scaling for diminishing returns
///     // app.add_plugins(StatusEffectPlugin::<Speed, SpeedModifier>::new(
///     //     StatusEffectApplication::sqrt()
///     // ));
///
///     // Or with custom power scaling
///     // app.add_plugins(StatusEffectPlugin::<Speed, SpeedModifier>::new(
///     //     StatusEffectApplication::with_power(0.7)
///     // ));
/// }
/// ```
pub struct StatusEffectPlugin<C, E>
where
    C: MutableComponent + Default,
    E: Event + Clone + StatusEffectApplicator<C>,
{
    config: StatusEffectApplication<C>,
    _marker: PhantomData<E>,
}

impl<C, E> Default for StatusEffectPlugin<C, E>
where
    C: MutableComponent + Default,
    E: Event + Clone + StatusEffectApplicator<C>,
{
    fn default() -> Self {
        Self {
            config: StatusEffectApplication::default(),
            _marker: PhantomData,
        }
    }
}

impl<C, E> StatusEffectPlugin<C, E>
where
    C: MutableComponent + Default,
    E: Event + Clone + StatusEffectApplicator<C>,
{
    /// Creates a new plugin with the specified configuration.
    #[must_use]
    pub fn new(config: StatusEffectApplication<C>) -> Self {
        Self {
            config,
            _marker: PhantomData,
        }
    }
}

impl<C, E> Plugin for StatusEffectPlugin<C, E>
where
    C: MutableComponent + Default + TypePath,
    E: Event + Clone + StatusEffectApplicator<C> + Reflectable + FromReflect,
{
    fn build(&self, app: &mut App) {
        app.register_type::<StatusEffectApplication<C>>();
        app.register_type::<ApplyStatusEffect<E>>();
        app.insert_resource(StatusEffectApplication::<C> {
            power: self.config.power,
            _marker: PhantomData,
        });
        app.add_observer(apply_status_effect_observer::<C, E>);
    }
}

/// A key naming what applied an effect, so its `Set` changes can be found again on removal.
///
/// One source keys one effect: a host with several effects per source makes the effect part of
/// the key (an item id plus the effect's index, say).
pub trait SetSource: Clone + PartialEq + Reflectable + FromReflect {}
impl<K: Clone + PartialEq + Reflectable + FromReflect> SetSource for K {}

/// The changes one application of a sourced effect made through its `Set` modifiers.
#[derive(Reflect, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppliedSet<K> {
    /// What applied the effect.
    pub source: K,
    /// `Set` target minus the value it replaced, one per `Set` modifier in visiting order.
    pub deltas: Vec<f32>,
}

/// The `Set` changes sourced effects made to this entity, newest last.
///
/// [`ApplySourcedStatusEffect`] pushes one entry per application that holds a `Set`;
/// [`RemoveSourcedStatusEffect`] takes the newest entry of its source, so repeated applications
/// of one source unwind last-in, first-out.
#[derive(Component, Reflect, Debug, Clone, PartialEq, Serialize, Deserialize)]
#[reflect(Component, Default)]
pub struct AppliedSets<K: SetSource> {
    entries: Vec<AppliedSet<K>>,
}

impl<K: SetSource> Default for AppliedSets<K> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl<K: SetSource> AppliedSets<K> {
    /// Records the deltas of one application of `source`.
    pub fn push(&mut self, source: K, deltas: Vec<f32>) {
        self.entries.push(AppliedSet { source, deltas });
    }

    /// Removes and returns the newest deltas recorded for `source`.
    pub fn pop(&mut self, source: &K) -> Option<Vec<f32>> {
        let index = self
            .entries
            .iter()
            .rposition(|entry| entry.source == *source)?;
        Some(self.entries.remove(index).deltas)
    }

    /// Every recorded application, oldest first.
    #[must_use]
    pub fn entries(&self) -> &[AppliedSet<K>] {
        &self.entries
    }

    /// True when nothing is recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// What removing a sourced effect does to the values its `Set` modifiers changed.
#[derive(Reflect, Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[reflect(Debug, PartialEq, Default)]
pub enum Unset {
    /// Subtract the recorded change, so changes made since the `Set` survive.
    #[default]
    Revert,
    /// Forget the recorded change and leave the value as it is.
    Drop,
}

/// Applies `effect` to `entity` like [`ApplyStatusEffect`] and records the changes its `Set`
/// modifiers make under `source` in the entity's [`AppliedSets<K>`].
///
/// Registered by [`SourcedStatusEffectPlugin`].
#[derive(EntityEvent, Reflect, Clone)]
#[reflect(Event)]
pub struct ApplySourcedStatusEffect<E: Event + Clone, K: SetSource> {
    /// The effect to apply.
    pub effect: E,
    /// The target entity.
    pub entity: Entity,
    /// What applies the effect.
    pub source: K,
}

/// Takes back one application of `effect` from `source`.
///
/// `Val` and `Percent` modifiers are applied negated (`scaled_by(-1.0)`). `Set` modifiers take the
/// newest record of `source` and, with [`Unset::Revert`], subtract it linearly; with
/// [`Unset::Drop`] the record is discarded and the value stays.
#[derive(EntityEvent, Reflect, Clone)]
#[reflect(Event)]
pub struct RemoveSourcedStatusEffect<E: Event + Clone, K: SetSource> {
    /// The effect as it was applied.
    pub effect: E,
    /// The target entity.
    pub entity: Entity,
    /// What applied the effect.
    pub source: K,
    /// What happens to the values the effect's `Set` modifiers changed.
    pub unset: Unset,
}

/// The change each `Set` modifier of `effect` would make to `component`, in visiting order.
fn set_deltas<C, E>(effect: &E, component: &C) -> Vec<f32>
where
    C: MutableComponent,
    E: StatusEffectApplicator<C>,
{
    let mut deltas = Vec::new();
    let _ = effect.map_modifiers(component, |modifier, current| {
        if let ValueModifier::Set(target) = modifier {
            deltas.push(target - current);
        }
        modifier
    });
    deltas
}

fn apply_sourced_status_effect_observer<C, E, K>(
    on: On<ApplySourcedStatusEffect<E, K>>,
    config: Res<StatusEffectApplication<C>>,
    mut q: Query<&mut C>,
    mut commands: Commands,
) where
    C: MutableComponent + Default,
    E: StatusEffectApplicator<C>,
    K: SetSource,
{
    let entity = on.entity;
    let Ok(mut component) = q.get_mut(entity) else {
        // Spawned but missing the component: insert its default and re-trigger
        if let Ok(mut entity_commands) = commands.get_spawned_entity(entity) {
            entity_commands.insert(C::default());
            commands.trigger(on.event().clone());
        }
        return;
    };
    let deltas = set_deltas(&on.effect, &*component);
    on.effect.apply(&mut component, config.power);
    if deltas.is_empty() {
        return;
    }
    // Queued, so applications and removals issued together update the record in order
    let source = on.source.clone();
    commands
        .entity(entity)
        .entry::<AppliedSets<K>>()
        .or_default()
        .and_modify(move |mut record| record.push(source, deltas));
}

fn remove_sourced_status_effect_observer<C, E, K>(
    on: On<RemoveSourcedStatusEffect<E, K>>,
    config: Res<StatusEffectApplication<C>>,
    mut q: Query<&mut C>,
    mut commands: Commands,
) where
    C: MutableComponent,
    E: StatusEffectApplicator<C>,
    K: SetSource,
{
    let entity = on.entity;
    let Ok(mut component) = q.get_mut(entity) else {
        return;
    };

    let mut holds_set = false;
    let reversed = on.effect.map_modifiers(&component, |modifier, _| {
        if modifier.is_set() {
            holds_set = true;
            ValueModifier::Val(0.0)
        } else {
            modifier.scaled_by(-1.0)
        }
    });
    reversed.apply(&mut component, config.power);
    if !holds_set {
        return;
    }

    // Queued behind any record update still pending for this entity
    let effect = on.effect.clone();
    let source = on.source.clone();
    let unset = on.unset;
    commands
        .entity(entity)
        .queue(move |mut entity: EntityWorldMut| {
            let deltas = entity
                .get_mut::<AppliedSets<K>>()
                .and_then(|mut record| record.pop(&source));
            if unset == Unset::Drop {
                return;
            }
            let Some(deltas) = deltas else {
                warn!("No recorded Set change to revert on {}", entity.id());
                return;
            };
            let Some(mut component) = entity.get_mut::<C>() else {
                return;
            };
            let mut recorded = deltas.into_iter();
            let reverted = effect.map_modifiers(&component, |modifier, _| {
                if modifier.is_set() {
                    ValueModifier::Val(-recorded.next().unwrap_or(0.0))
                } else {
                    ValueModifier::Val(0.0)
                }
            });
            reverted.apply(&mut component, scaling::LINEAR);
        });
}

/// Registers [`ApplySourcedStatusEffect<E, K>`] and [`RemoveSourcedStatusEffect<E, K>`] for
/// component `C`, recording `Set` changes in [`AppliedSets<K>`].
///
/// Uses the power of the [`StatusEffectApplication<C>`] that [`StatusEffectPlugin`] configures,
/// linear when there is none.
pub struct SourcedStatusEffectPlugin<C, E, K>(PhantomData<(C, E, K)>);

impl<C, E, K> Default for SourcedStatusEffectPlugin<C, E, K> {
    fn default() -> Self {
        Self(PhantomData)
    }
}

impl<C, E, K> Plugin for SourcedStatusEffectPlugin<C, E, K>
where
    C: MutableComponent + Default + TypePath,
    E: StatusEffectApplicator<C> + Reflectable + FromReflect,
    K: SetSource,
{
    fn build(&self, app: &mut App) {
        app.register_type::<AppliedSets<K>>();
        app.register_type::<Unset>();
        app.register_type::<ApplySourcedStatusEffect<E, K>>();
        app.register_type::<RemoveSourcedStatusEffect<E, K>>();
        if !app
            .world()
            .contains_resource::<StatusEffectApplication<C>>()
        {
            app.insert_resource(StatusEffectApplication::<C>::default());
        }
        app.add_observer(apply_sourced_status_effect_observer::<C, E, K>);
        app.add_observer(remove_sourced_status_effect_observer::<C, E, K>);
    }
}

/// Marker component used to organize status effect observers in the entity hierarchy.
///
/// When using [`status_effect_observer!`], observers are attached to entities
/// with this marker, making them easier to inspect in debugging tools.
#[derive(Component, Reflect)]
#[reflect(Component)]
pub struct StatusEffectObserverMarker;

/// Macro for registering status effect observers with organized entity hierarchy.
///
/// This macro creates observers that are attached to marker entities for easier
/// inspection and debugging. Inspired by bevy_fsm's `fsm_observer!` macro.
///
/// # Usage
///
/// ```rust
/// use bevy::prelude::*;
/// use msg_status_effect::prelude::*;
///
/// // Define a component and effect type
/// #[derive(Component, Reflect)]
/// struct Speed(f32);
///
/// #[derive(Event, Reflect, Clone, Copy)]
/// struct SpeedModifier(ValueModifier);
///
/// impl StatusEffectApplicator<Speed> for SpeedModifier {
///     fn modifier(&self) -> ValueModifier { self.0 }
///     fn apply(&self, component: &mut Speed, power: f32) {
///         component.0 = self.0.apply_scaled(component.0, power);
///     }
///
///     fn map_modifiers(
///         &self,
///         component: &Speed,
///         mut f: impl FnMut(ValueModifier, f32) -> ValueModifier,
///     ) -> Self {
///         Self(f(self.0, component.0))
///     }
/// }
///
/// // Observer function for the effect
/// fn on_apply_speed_modifier(
///     on: On<ApplyStatusEffect<SpeedModifier>>,
///     mut q_speed: Query<&mut Speed>,
/// ) {
///     let entity = on.entity;
///     if let Ok(mut speed) = q_speed.get_mut(entity) {
///         on.effect.apply(&mut speed, 1.0);
///     }
/// }
///
/// // Register in your plugin
/// fn plugin(app: &mut App) {
///     status_effect_observer!(app, SpeedModifier, on_apply_speed_modifier);
/// }
/// ```
///
/// # Organization
///
/// This macro spawns a marker entity named after the observer function
/// (e.g., "on_apply_walk_speed") for visibility in entity inspectors,
/// and registers a global observer that responds to the effect on any entity.
/// Uses pure snake_case naming consistent with fsm_observer!.
#[macro_export]
macro_rules! status_effect_observer {
    ($app:expr, $effect_type:ty, $observer_fn:ident) => {{
        // Create marker entity for this observer group
        let marker_name = concat!(stringify!($effect_type), "_observer");

        // Spawn marker entity for visibility in entity inspectors
        $app.world_mut()
            .spawn((Name::new(marker_name), $crate::StatusEffectObserverMarker));

        // Register a global observer that responds to the effect on any entity
        $app.add_observer($observer_fn);
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    // ============================================================================
    // ValueModifier Unit Tests
    // ============================================================================

    #[test]
    fn value_modifier_delta_val_ignores_base() {
        assert_eq!(ValueModifier::Val(3.0).delta(40.0, 2.0), 6.0);
        assert_eq!(ValueModifier::Val(3.0).delta(0.0, 2.0), 6.0);
    }

    #[test]
    fn value_modifier_delta_percent_is_share_of_base() {
        assert_eq!(ValueModifier::Percent(50.0).delta(40.0, 1.0), 20.0);
        assert_eq!(ValueModifier::Percent(-50.0).delta(40.0, 2.0), -40.0);
    }

    #[test]
    fn value_modifier_apply_additive_adds_delta() {
        assert_eq!(ValueModifier::Val(5.0).apply_additive(10.0, 2.0), 20.0);
        assert_eq!(ValueModifier::Percent(50.0).apply_additive(10.0, 1.0), 15.0);
    }

    #[test]
    fn value_modifier_apply_additive_floors_at_zero() {
        assert_eq!(ValueModifier::Val(-10.0).apply_additive(4.0, 1.0), 0.0);
        assert_eq!(ValueModifier::Percent(-150.0).apply_additive(4.0, 1.0), 0.0);
    }

    #[test]
    fn value_modifier_scaled_flat_leaves_percent_unchanged() {
        let percent = ValueModifier::Percent(25.0);
        assert_eq!(percent.scaled_flat(3.0), percent);
        assert_eq!(
            ValueModifier::Val(2.0).scaled_flat(3.0),
            ValueModifier::Val(6.0)
        );
    }

    #[test]
    fn value_modifier_apply_linear() {
        // Linear scaling (power = 1.0): standard addition
        assert!((ValueModifier::Val(10.0).apply_scaled(100.0, 1.0) - 110.0).abs() < 0.001);

        // Linear percentage: +50% = 1.5x
        let result = ValueModifier::Percent(50.0).apply_scaled(100.0, 1.0);
        assert!((result - 150.0).abs() < 0.001);

        // Linear percentage: -10% = 0.9x
        let result = ValueModifier::Percent(-10.0).apply_scaled(100.0, 1.0);
        assert!((result - 90.0).abs() < 0.001);
    }

    #[test]
    fn value_modifier_apply_scaled_sqrt() {
        // Square root scaling (power = 0.5): quadratic addition
        // Formula: (current^2 + val^2)^0.5
        let result = ValueModifier::Val(30.0).apply_scaled(40.0, 0.5);
        // (40^2 + 30^2)^0.5 = sqrt(2500) = 50
        assert!((result - 50.0).abs() < 0.001);

        // Negative val: subtraction with scaling
        let result = ValueModifier::Val(-30.0).apply_scaled(40.0, 0.5);
        // (40^2 - 30^2)^0.5 = sqrt(700) = ~26.46
        assert!((result - 26.46).abs() < 0.01);

        // Subtraction clamped to 0
        let result = ValueModifier::Val(-50.0).apply_scaled(30.0, 0.5);
        // (30^2 - 50^2)^0.5 = sqrt(-1600) -> clamped to 0
        assert_eq!(result, 0.0);
    }

    #[test]
    fn value_modifier_apply_scaled_percent() {
        // Sqrt scaling: +50% -> 1.5^0.5 = ~1.2247x
        let result = ValueModifier::Percent(50.0).apply_scaled(100.0, 0.5);
        // 100 * 1.5^0.5 = ~122.47
        assert!((result - 122.47).abs() < 0.1);

        // Sqrt scaling: -10% -> 0.9^0.5 = ~0.9487x
        let result = ValueModifier::Percent(-10.0).apply_scaled(100.0, 0.5);
        // 100 * 0.9^0.5 = ~94.87
        assert!((result - 94.87).abs() < 0.1);

        // Edge case: -100% = 0x, clamped
        let result = ValueModifier::Percent(-100.0).apply_scaled(100.0, 0.5);
        assert_eq!(result, 0.0);

        // Edge case: -150% would be negative multiplier, clamped to 0
        let result = ValueModifier::Percent(-150.0).apply_scaled(100.0, 0.5);
        assert_eq!(result, 0.0);
    }

    #[test]
    fn value_modifier_constructors() {
        let flat = ValueModifier::flat(10.0);
        assert!(flat.is_flat());
        assert!(!flat.is_percent());
        assert_eq!(flat.flat_value(), 10.0);
        assert_eq!(flat.percent_value(), 0.0);

        let percent = ValueModifier::percent(25.0);
        assert!(!percent.is_flat());
        assert!(percent.is_percent());
        assert_eq!(percent.flat_value(), 0.0);
        assert_eq!(percent.percent_value(), 25.0);
    }

    #[test]
    fn value_modifier_scaled_by() {
        let flat = ValueModifier::flat(10.0);
        assert_eq!(flat.scaled_by(2.0), ValueModifier::Val(20.0));

        let percent = ValueModifier::percent(50.0);
        assert_eq!(percent.scaled_by(0.5), ValueModifier::Percent(25.0));
    }

    #[test]
    fn status_effect_application_presets() {
        #[derive(Component, Reflect)]
        struct TestComponent;

        let linear = StatusEffectApplication::<TestComponent>::linear();
        assert!((linear.power - 1.0).abs() < 0.001);

        let sqrt = StatusEffectApplication::<TestComponent>::sqrt();
        assert!((sqrt.power - 0.5).abs() < 0.001);

        let cube_root = StatusEffectApplication::<TestComponent>::cube_root();
        assert!((cube_root.power - (1.0 / 3.0)).abs() < 0.001);

        let square = StatusEffectApplication::<TestComponent>::square();
        assert!((square.power - 2.0).abs() < 0.001);

        let custom = StatusEffectApplication::<TestComponent>::with_power(0.7);
        assert!((custom.power - 0.7).abs() < 0.001);
    }

    // ============================================================================
    // ValueModifier Edge Case Tests
    // ============================================================================

    #[test]
    fn value_modifier_zero_current_value() {
        // Adding to zero
        let result = ValueModifier::Val(50.0).apply_scaled(0.0, 1.0);
        assert!((result - 50.0).abs() < 0.001);

        // Percentage on zero should stay zero
        let result = ValueModifier::Percent(100.0).apply_scaled(0.0, 1.0);
        assert_eq!(result, 0.0);

        // Zero with sqrt scaling
        let result = ValueModifier::Val(50.0).apply_scaled(0.0, 0.5);
        assert!((result - 50.0).abs() < 0.001);
    }

    #[test]
    fn value_modifier_zero_modifier_value() {
        // Zero flat value should not change current
        let result = ValueModifier::Val(0.0).apply_scaled(100.0, 1.0);
        assert!((result - 100.0).abs() < 0.001);

        // Zero percent should not change current
        let result = ValueModifier::Percent(0.0).apply_scaled(100.0, 1.0);
        assert!((result - 100.0).abs() < 0.001);
    }

    #[test]
    fn value_modifier_very_large_values() {
        // Large flat value
        let result = ValueModifier::Val(1000000.0).apply_scaled(100.0, 1.0);
        assert!((result - 1000100.0).abs() < 1.0);

        // Large percentage (10x multiplier)
        let result = ValueModifier::Percent(900.0).apply_scaled(100.0, 1.0);
        assert!((result - 1000.0).abs() < 0.001);
    }

    #[test]
    fn value_modifier_small_values() {
        // Very small flat value
        let result = ValueModifier::Val(0.001).apply_scaled(100.0, 1.0);
        assert!((result - 100.001).abs() < 0.0001);

        // Very small percentage
        let result = ValueModifier::Percent(0.1).apply_scaled(100.0, 1.0);
        assert!((result - 100.1).abs() < 0.001);
    }

    #[test]
    fn value_modifier_cube_root_scaling() {
        // Cube root scaling (power = 1/3): strong diminishing returns
        // Formula: (current^3 + val^3)^(1/3)
        let result = ValueModifier::Val(30.0).apply_scaled(40.0, scaling::CUBE_ROOT);
        // (40^3 + 30^3)^(1/3) = (64000 + 27000)^(1/3) = 91000^(1/3) = ~45.0
        assert!((result - 45.0).abs() < 0.5);

        // Cube root percentage
        let result = ValueModifier::Percent(100.0).apply_scaled(100.0, scaling::CUBE_ROOT);
        // 100 * 2^(1/3) = ~126
        assert!((result - 126.0).abs() < 0.5);
    }

    #[test]
    fn value_modifier_square_scaling() {
        // Square scaling (power = 2): increasing returns
        // Formula: (sqrt(current) + sqrt(val))^2
        let result = ValueModifier::Val(21.0).apply_scaled(100.0, scaling::SQUARE);
        // (sqrt(100) + sqrt(21))^2 = (10 + 4.58)^2 = ~212.2
        assert!((result - 212.2).abs() < 1.0);

        // Square percentage
        let result = ValueModifier::Percent(50.0).apply_scaled(100.0, scaling::SQUARE);
        // 100 * 1.5^2 = 225
        assert!((result - 225.0).abs() < 0.001);
    }

    #[test]
    fn value_modifier_cube_scaling() {
        // Cube scaling (power = 3): strong increasing returns
        let result = ValueModifier::Percent(50.0).apply_scaled(100.0, scaling::CUBE);
        // 100 * 1.5^3 = 337.5
        assert!((result - 337.5).abs() < 0.001);
    }

    #[test]
    fn value_modifier_apply_no_scaling() {
        // Test the simple apply() method (linear, no scaling)
        assert!((ValueModifier::Val(10.0).apply(100.0) - 110.0).abs() < 0.001);
        assert!((ValueModifier::Percent(50.0).apply(100.0) - 150.0).abs() < 0.001);
        assert!((ValueModifier::Percent(-25.0).apply(100.0) - 75.0).abs() < 0.001);
    }

    #[test]
    fn value_modifier_default() {
        let default = ValueModifier::default();
        assert_eq!(default, ValueModifier::Val(0.0));
        // Default should not change value
        assert!((default.apply(100.0) - 100.0).abs() < 0.001);
    }

    #[test]
    fn value_modifier_scaled_by_zero() {
        let flat = ValueModifier::flat(100.0);
        assert_eq!(flat.scaled_by(0.0), ValueModifier::Val(0.0));

        let percent = ValueModifier::percent(50.0);
        assert_eq!(percent.scaled_by(0.0), ValueModifier::Percent(0.0));
    }

    #[test]
    fn value_modifier_scaled_by_negative() {
        let flat = ValueModifier::flat(10.0);
        assert_eq!(flat.scaled_by(-1.0), ValueModifier::Val(-10.0));

        let percent = ValueModifier::percent(50.0);
        assert_eq!(percent.scaled_by(-1.0), ValueModifier::Percent(-50.0));
    }

    #[test]
    fn value_modifier_subtraction_with_various_scaling() {
        // Linear subtraction
        let result = ValueModifier::Val(-30.0).apply_scaled(100.0, 1.0);
        assert!((result - 70.0).abs() < 0.001);

        // Sqrt subtraction (diminishing returns on subtraction too)
        let result = ValueModifier::Val(-60.0).apply_scaled(100.0, 0.5);
        // (100^2 - 60^2)^0.5 = sqrt(10000 - 3600) = sqrt(6400) = 80
        assert!((result - 80.0).abs() < 0.001);

        // Subtraction exceeding current value clamps to 0
        let result = ValueModifier::Val(-150.0).apply_scaled(100.0, 0.5);
        assert_eq!(result, 0.0);
    }

    #[test]
    fn scaling_constants_values() {
        assert_eq!(scaling::LINEAR, 1.0);
        assert_eq!(scaling::SQRT, 0.5);
        assert!((scaling::CUBE_ROOT - 0.333333).abs() < 0.001);
        assert_eq!(scaling::SQUARE, 2.0);
        assert_eq!(scaling::CUBE, 3.0);
    }

    // ============================================================================
    // StatusEffectApplication Tests
    // ============================================================================

    #[test]
    fn status_effect_application_default() {
        #[derive(Component, Reflect)]
        struct TestComponent;

        let default = StatusEffectApplication::<TestComponent>::default();
        assert_eq!(default.power, scaling::LINEAR);
    }

    // ============================================================================
    // Integration Tests - Full Plugin System
    // ============================================================================

    /// Test component for integration tests
    #[derive(Component, Reflect, Default)]
    struct TestSpeed {
        value: f32,
    }

    impl TestSpeed {
        fn new(value: f32) -> Self {
            Self { value }
        }
    }

    /// Test effect for modifying TestSpeed
    #[derive(Event, Reflect, Clone, Copy)]
    struct TestSpeedEffect(ValueModifier);

    impl StatusEffectApplicator<TestSpeed> for TestSpeedEffect {
        fn modifier(&self) -> ValueModifier {
            self.0
        }

        fn apply(&self, component: &mut TestSpeed, power: f32) {
            component.value = self.0.apply_scaled(component.value, power);
        }

        fn map_modifiers(
            &self,
            component: &TestSpeed,
            mut f: impl FnMut(ValueModifier, f32) -> ValueModifier,
        ) -> Self {
            Self(f(self.0, component.value))
        }
    }

    #[test]
    fn integration_plugin_registers_observer_and_resource() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::default());

        app.update();

        // Verify resource is inserted
        assert!(
            app.world()
                .contains_resource::<StatusEffectApplication<TestSpeed>>()
        );

        // Verify default power is linear
        let config = app.world().resource::<StatusEffectApplication<TestSpeed>>();
        assert_eq!(config.power, scaling::LINEAR);
    }

    #[test]
    fn integration_apply_status_effect_flat_linear() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::default());

        // Spawn entity with component
        let entity = app.world_mut().spawn(TestSpeed::new(100.0)).id();

        app.update();

        // Trigger effect
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Val(20.0)),
            entity,
        });

        app.update();

        // Verify effect was applied
        let speed = app.world().get::<TestSpeed>(entity).unwrap();
        assert!((speed.value - 120.0).abs() < 0.001);
    }

    #[test]
    fn integration_apply_status_effect_percent_linear() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::default());

        let entity = app.world_mut().spawn(TestSpeed::new(100.0)).id();

        app.update();

        // Apply +50% effect
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Percent(50.0)),
            entity,
        });

        app.update();

        let speed = app.world().get::<TestSpeed>(entity).unwrap();
        assert!((speed.value - 150.0).abs() < 0.001);
    }

    #[test]
    fn integration_apply_status_effect_with_sqrt_scaling() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::new(
            StatusEffectApplication::sqrt(),
        ));

        let entity = app.world_mut().spawn(TestSpeed::new(40.0)).id();

        app.update();

        // Apply +30 with sqrt scaling: sqrt(40^2 + 30^2) = 50
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Val(30.0)),
            entity,
        });

        app.update();

        let speed = app.world().get::<TestSpeed>(entity).unwrap();
        assert!((speed.value - 50.0).abs() < 0.001);
    }

    #[test]
    fn integration_apply_status_effect_with_custom_power() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::new(
            StatusEffectApplication::with_power(0.7),
        ));

        let entity = app.world_mut().spawn(TestSpeed::new(100.0)).id();

        app.update();

        // Apply +50% with power=0.7: 100 * 1.5^0.7 = ~136.8
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Percent(50.0)),
            entity,
        });

        app.update();

        let speed = app.world().get::<TestSpeed>(entity).unwrap();
        let expected = 100.0 * 1.5_f32.powf(0.7);
        assert!((speed.value - expected).abs() < 0.1);
    }

    #[test]
    fn integration_multiple_effects_stack() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::default());

        let entity = app.world_mut().spawn(TestSpeed::new(100.0)).id();

        app.update();

        // Apply first effect: +20
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Val(20.0)),
            entity,
        });

        app.update();

        // Apply second effect: +10%
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Percent(10.0)),
            entity,
        });

        app.update();

        // 100 + 20 = 120, then 120 * 1.1 = 132
        let speed = app.world().get::<TestSpeed>(entity).unwrap();
        assert!((speed.value - 132.0).abs() < 0.001);
    }

    #[test]
    fn integration_effect_on_nonexistent_entity_no_panic() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::default());

        app.update();

        // Trigger effect on entity that doesn't exist
        let fake_entity = Entity::from_raw_u32(9999).unwrap();
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Val(20.0)),
            entity: fake_entity,
        });

        // Should not panic
        app.update();
    }

    #[test]
    fn integration_effect_on_entity_without_component_auto_inserts() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::default());

        // Spawn entity WITHOUT TestSpeed component
        let entity = app.world_mut().spawn_empty().id();

        app.update();

        // Trigger effect - should auto-insert component and apply effect
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Val(20.0)),
            entity,
        });

        // First update: observer runs, queues insert + re-trigger
        app.update();
        // Second update: re-triggered observer applies effect to inserted component
        app.update();

        // Component should now exist with default (0.0) + effect (20.0)
        let speed = app.world().get::<TestSpeed>(entity).unwrap();
        assert!((speed.value - 20.0).abs() < 0.001);
    }

    #[test]
    fn integration_auto_insert_with_percent_effect() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::default());

        // Spawn entity WITHOUT TestSpeed component
        let entity = app.world_mut().spawn_empty().id();

        app.update();

        // Trigger percent effect on entity without component
        // Default TestSpeed.value is 0.0, so +50% of 0 = 0
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Percent(50.0)),
            entity,
        });

        app.update();
        app.update();

        // Component should exist with default value (percent of 0 is still 0)
        let speed = app.world().get::<TestSpeed>(entity).unwrap();
        assert!((speed.value - 0.0).abs() < 0.001);
    }

    #[test]
    fn integration_auto_insert_with_custom_default() {
        /// Component with non-zero default for testing
        #[derive(Component, Reflect)]
        struct TestArmor {
            value: f32,
        }

        impl Default for TestArmor {
            fn default() -> Self {
                Self { value: 10.0 } // Non-zero default
            }
        }

        #[derive(Event, Reflect, Clone, Copy)]
        struct TestArmorEffect(ValueModifier);

        impl StatusEffectApplicator<TestArmor> for TestArmorEffect {
            fn modifier(&self) -> ValueModifier {
                self.0
            }
            fn apply(&self, component: &mut TestArmor, power: f32) {
                component.value = self.0.apply_scaled(component.value, power);
            }

            fn map_modifiers(
                &self,
                component: &TestArmor,
                mut f: impl FnMut(ValueModifier, f32) -> ValueModifier,
            ) -> Self {
                Self(f(self.0, component.value))
            }
        }

        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestArmor, TestArmorEffect>::default());

        let entity = app.world_mut().spawn_empty().id();

        app.update();

        // Apply +50% to entity without component
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestArmorEffect(ValueModifier::Percent(50.0)),
            entity,
        });

        app.update();
        app.update();

        // Default is 10.0, +50% = 15.0
        let armor = app.world().get::<TestArmor>(entity).unwrap();
        assert!((armor.value - 15.0).abs() < 0.001);
    }

    // ============================================================================
    // Integration Tests - Multiple Component Types
    // ============================================================================

    /// Second test component for multi-type tests
    #[derive(Component, Reflect, Default)]
    struct TestHealth {
        current: f32,
        max: f32,
    }

    impl TestHealth {
        fn new(current: f32, max: f32) -> Self {
            Self { current, max }
        }
    }

    /// Effect for TestHealth
    #[derive(Event, Reflect, Clone, Copy)]
    struct TestHealthEffect(ValueModifier);

    impl StatusEffectApplicator<TestHealth> for TestHealthEffect {
        fn modifier(&self) -> ValueModifier {
            self.0
        }

        fn apply(&self, component: &mut TestHealth, power: f32) {
            let ratio = component.current / component.max;
            component.max = self.0.apply_scaled(component.max, power);
            component.current = component.max * ratio;
        }

        fn map_modifiers(
            &self,
            component: &TestHealth,
            mut f: impl FnMut(ValueModifier, f32) -> ValueModifier,
        ) -> Self {
            Self(f(self.0, component.max))
        }
    }

    #[test]
    fn integration_multiple_component_types_independent() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::default());
        app.add_plugins(StatusEffectPlugin::<TestHealth, TestHealthEffect>::new(
            StatusEffectApplication::sqrt(),
        ));

        let entity = app
            .world_mut()
            .spawn((TestSpeed::new(100.0), TestHealth::new(50.0, 100.0)))
            .id();

        app.update();

        // Apply speed effect (linear)
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Val(20.0)),
            entity,
        });

        // Apply health effect (sqrt scaling)
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestHealthEffect(ValueModifier::Percent(50.0)),
            entity,
        });

        app.update();

        // Speed: 100 + 20 = 120 (linear)
        let speed = app.world().get::<TestSpeed>(entity).unwrap();
        assert!((speed.value - 120.0).abs() < 0.001);

        // Health max: 100 * 1.5^0.5 = ~122.47 (sqrt scaling)
        // Health current: 122.47 * 0.5 = ~61.24
        let health = app.world().get::<TestHealth>(entity).unwrap();
        assert!((health.max - 122.47).abs() < 0.1);
        assert!((health.current - 61.24).abs() < 0.1);
    }

    // ============================================================================
    // Integration Tests - status_effect_observer! Macro
    // ============================================================================

    /// Component for macro tests
    #[derive(Component, Reflect)]
    struct MacroTestComponent {
        value: f32,
    }

    /// Effect type for macro tests
    #[derive(Event, Reflect, Clone, Copy)]
    struct MacroTestEffect(ValueModifier);

    /// Custom observer function for macro tests
    fn on_macro_test_effect(
        on: On<ApplyStatusEffect<MacroTestEffect>>,
        mut q: Query<&mut MacroTestComponent>,
    ) {
        let entity = on.entity;
        if let Ok(mut component) = q.get_mut(entity) {
            // Apply with linear scaling for simplicity
            component.value = on.effect.0.apply_scaled(component.value, 1.0);
        }
    }

    #[test]
    fn integration_status_effect_observer_macro() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);

        // Use the macro to register the observer
        status_effect_observer!(app, MacroTestEffect, on_macro_test_effect);

        let entity = app
            .world_mut()
            .spawn(MacroTestComponent { value: 100.0 })
            .id();

        app.update();

        // Verify marker entity was created
        let marker_count = app
            .world_mut()
            .query_filtered::<Entity, With<StatusEffectObserverMarker>>()
            .iter(app.world())
            .count();
        assert_eq!(marker_count, 1);

        // Trigger effect
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: MacroTestEffect(ValueModifier::Val(50.0)),
            entity,
        });

        app.update();

        // Verify effect was applied
        let component = app.world().get::<MacroTestComponent>(entity).unwrap();
        assert!((component.value - 150.0).abs() < 0.001);
    }

    #[test]
    fn integration_macro_creates_named_marker() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);

        status_effect_observer!(app, MacroTestEffect, on_macro_test_effect);

        app.update();

        // Find the marker entity and check its name
        // The marker is named "{EffectType}_observer"
        let mut found_name = false;
        for (entity, marker) in app
            .world_mut()
            .query::<(Entity, &StatusEffectObserverMarker)>()
            .iter(app.world())
        {
            if let Some(name) = app.world().get::<Name>(entity)
                && name.as_str() == "MacroTestEffect_observer"
            {
                found_name = true;
            }
            let _ = marker; // Use the marker to avoid warning
        }

        assert!(
            found_name,
            "Expected marker entity with name 'MacroTestEffect_observer'"
        );
    }

    // ============================================================================
    // Integration Tests - Effect Stacking with Different Scaling
    // ============================================================================

    #[test]
    fn integration_stacking_effects_sqrt_scaling() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::new(
            StatusEffectApplication::sqrt(),
        ));

        let entity = app.world_mut().spawn(TestSpeed::new(100.0)).id();

        app.update();

        // Apply multiple flat effects with sqrt scaling
        // First: sqrt(100^2 + 60^2) = sqrt(13600) = ~116.62
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Val(60.0)),
            entity,
        });

        app.update();

        let speed = app.world().get::<TestSpeed>(entity).unwrap();
        assert!((speed.value - 116.62).abs() < 0.1);

        // Second: sqrt(116.62^2 + 80^2) = sqrt(20000) = ~141.42
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Val(80.0)),
            entity,
        });

        app.update();

        let speed = app.world().get::<TestSpeed>(entity).unwrap();
        assert!((speed.value - 141.42).abs() < 0.1);
    }

    #[test]
    fn integration_negative_effects() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::default());

        let entity = app.world_mut().spawn(TestSpeed::new(100.0)).id();

        app.update();

        // Apply negative flat effect
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Val(-30.0)),
            entity,
        });

        app.update();

        let speed = app.world().get::<TestSpeed>(entity).unwrap();
        assert!((speed.value - 70.0).abs() < 0.001);
    }

    #[test]
    fn integration_negative_percent_effect() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::default());

        let entity = app.world_mut().spawn(TestSpeed::new(100.0)).id();

        app.update();

        // Apply -25% effect (slow)
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Percent(-25.0)),
            entity,
        });

        app.update();

        let speed = app.world().get::<TestSpeed>(entity).unwrap();
        assert!((speed.value - 75.0).abs() < 0.001);
    }

    // ============================================================================
    // Integration Tests - Real World Scenarios
    // ============================================================================

    /// Simulates a buff that increases speed by percentage
    #[test]
    fn scenario_speed_buff() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::new(
            StatusEffectApplication::sqrt(),
        ));

        let entity = app.world_mut().spawn(TestSpeed::new(100.0)).id();

        app.update();

        // Player picks up two speed buffs (+30% each)
        // With sqrt scaling, these should have diminishing returns
        for _ in 0..2 {
            app.world_mut().commands().trigger(ApplyStatusEffect {
                effect: TestSpeedEffect(ValueModifier::Percent(30.0)),
                entity,
            });
            app.update();
        }

        let speed = app.world().get::<TestSpeed>(entity).unwrap();

        // First buff: 100 * 1.3^0.5 = ~114.02
        // Second buff: 114.02 * 1.3^0.5 = ~130.0
        // Without sqrt scaling it would be: 100 * 1.3 * 1.3 = 169
        // So we should be significantly less than 169
        assert!(speed.value < 140.0);
        assert!(speed.value > 120.0);
    }

    /// Simulates health regeneration that preserves health ratio
    #[test]
    fn scenario_max_health_increase_preserves_ratio() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestHealth, TestHealthEffect>::default());

        // Player at 75% health
        let entity = app.world_mut().spawn(TestHealth::new(75.0, 100.0)).id();

        app.update();

        // Gain +50 max health
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestHealthEffect(ValueModifier::Val(50.0)),
            entity,
        });

        app.update();

        let health = app.world().get::<TestHealth>(entity).unwrap();
        // New max: 150
        // Current should be 150 * 0.75 = 112.5
        assert!((health.max - 150.0).abs() < 0.001);
        assert!((health.current - 112.5).abs() < 0.001);
    }

    /// Simulates multiple entities receiving the same effect
    #[test]
    fn scenario_multiple_entities_same_effect() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::default());

        let entity1 = app.world_mut().spawn(TestSpeed::new(100.0)).id();
        let entity2 = app.world_mut().spawn(TestSpeed::new(80.0)).id();
        let entity3 = app.world_mut().spawn(TestSpeed::new(120.0)).id();

        app.update();

        // Apply same effect to all entities
        for entity in [entity1, entity2, entity3] {
            app.world_mut().commands().trigger(ApplyStatusEffect {
                effect: TestSpeedEffect(ValueModifier::Percent(25.0)),
                entity,
            });
        }

        app.update();

        assert!((app.world().get::<TestSpeed>(entity1).unwrap().value - 125.0).abs() < 0.001);
        assert!((app.world().get::<TestSpeed>(entity2).unwrap().value - 100.0).abs() < 0.001);
        assert!((app.world().get::<TestSpeed>(entity3).unwrap().value - 150.0).abs() < 0.001);
    }

    // ============================================================================
    // API Verification Tests
    // ============================================================================

    /// Test that ApplyStatusEffect struct fields are accessible
    #[test]
    fn api_apply_status_effect_struct_fields() {
        let effect = TestSpeedEffect(ValueModifier::Val(10.0));
        let entity = Entity::from_raw_u32(1).unwrap();

        let apply_event = ApplyStatusEffect { effect, entity };

        // Verify both fields are accessible
        assert_eq!(apply_event.effect.0, ValueModifier::Val(10.0));
        assert_eq!(apply_event.entity.to_bits(), entity.to_bits());
    }

    /// Test that ApplyStatusEffect can be cloned
    #[test]
    fn api_apply_status_effect_clone() {
        let effect = TestSpeedEffect(ValueModifier::Percent(25.0));
        let entity = Entity::from_raw_u32(42).unwrap();

        let original = ApplyStatusEffect { effect, entity };
        #[allow(clippy::clone_on_copy)]
        let cloned = original.clone();

        assert_eq!(original.effect.0, cloned.effect.0);
        assert_eq!(original.entity.to_bits(), cloned.entity.to_bits());
    }

    /// Test that ApplyStatusEffect can be copied
    #[test]
    fn api_apply_status_effect_copy() {
        let effect = TestSpeedEffect(ValueModifier::Val(5.0));
        let entity = Entity::from_raw_u32(100).unwrap();

        let original = ApplyStatusEffect { effect, entity };
        let copied = original; // Copy, not move

        // Both should be usable after copy
        assert_eq!(original.effect.0, copied.effect.0);
    }

    /// Test triggering multiple effects on same entity in single update
    #[test]
    fn api_multiple_triggers_same_entity_single_update() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::default());

        let entity = app.world_mut().spawn(TestSpeed::new(100.0)).id();

        app.update();

        // Trigger multiple effects before updating
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Val(10.0)),
            entity,
        });
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Val(20.0)),
            entity,
        });
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Percent(10.0)),
            entity,
        });

        app.update();

        // All effects should be applied: 100 + 10 + 20 = 130, then 130 * 1.1 = 143
        let speed = app.world().get::<TestSpeed>(entity).unwrap();
        assert!((speed.value - 143.0).abs() < 0.001);
    }

    /// Test that world.trigger works directly (not just commands)
    #[test]
    fn api_direct_world_trigger() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::default());

        let entity = app.world_mut().spawn(TestSpeed::new(100.0)).id();

        app.update();

        // Use world_mut().trigger directly
        app.world_mut().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Val(50.0)),
            entity,
        });

        // No app.update() needed - trigger is immediate on world

        let speed = app.world().get::<TestSpeed>(entity).unwrap();
        assert!((speed.value - 150.0).abs() < 0.001);
    }

    /// Test On<T> parameter in custom observers
    #[test]
    fn api_custom_observer_on_parameter() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);

        // Define a custom component for this test
        #[derive(Component, Reflect)]
        struct CustomValue(f32);

        #[derive(Event, Reflect, Clone, Copy)]
        struct CustomEffect(f32);

        // Custom observer using On<T>
        fn custom_observer(
            on: On<ApplyStatusEffect<CustomEffect>>,
            mut q: Query<&mut CustomValue>,
        ) {
            if let Ok(mut value) = q.get_mut(on.entity) {
                value.0 += on.effect.0;
            }
        }

        // Register the custom observer
        app.add_observer(custom_observer);

        let entity = app.world_mut().spawn(CustomValue(10.0)).id();

        app.update();

        app.world_mut().trigger(ApplyStatusEffect {
            effect: CustomEffect(5.0),
            entity,
        });

        let value = app.world().get::<CustomValue>(entity).unwrap();
        assert!((value.0 - 15.0).abs() < 0.001);
    }

    /// Test that despawned entities don't cause panics
    #[test]
    fn api_despawned_entity_safety() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::default());

        let entity = app.world_mut().spawn(TestSpeed::new(100.0)).id();

        app.update();

        // Despawn the entity
        app.world_mut().despawn(entity);

        app.update();

        // Try to trigger effect on despawned entity - should not panic
        app.world_mut().commands().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Val(20.0)),
            entity,
        });

        // Should not panic
        app.update();
    }

    /// Test EntityEvent derivation is working (entity targeting)
    #[test]
    fn api_entity_event_targeting() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::default());

        // Create two entities
        let entity1 = app.world_mut().spawn(TestSpeed::new(100.0)).id();
        let entity2 = app.world_mut().spawn(TestSpeed::new(200.0)).id();

        app.update();

        // Trigger effect only on entity1
        app.world_mut().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Val(50.0)),
            entity: entity1,
        });

        // entity1 should be affected, entity2 should not
        assert!((app.world().get::<TestSpeed>(entity1).unwrap().value - 150.0).abs() < 0.001);
        assert!((app.world().get::<TestSpeed>(entity2).unwrap().value - 200.0).abs() < 0.001);
    }

    // ============================================================================
    // Set and Sourced Effects
    // ============================================================================

    #[test]
    fn value_modifier_set_ignores_current_and_power() {
        let set = ValueModifier::set(5.0);
        assert!(set.is_set());
        assert_eq!(set.apply(40.0), 5.0);
        assert_eq!(set.apply_scaled(40.0, 0.5), 5.0);
        assert_eq!(set.apply_scaled(-40.0, 2.0), 5.0);
        assert_eq!(set.apply_additive(40.0, 3.0), 5.0);
        assert_eq!(set.delta(40.0, 3.0), -35.0);
        assert_eq!(set.flat_value(), 0.0);
        assert_eq!(set.percent_value(), 0.0);
    }

    #[test]
    fn value_modifier_set_keeps_target_under_repetition_but_converts_units() {
        let set = ValueModifier::Set(2.0);
        assert_eq!(set.scaled_by(-1.0), set);
        assert_eq!(set.scaled_flat(3.0), ValueModifier::Set(6.0));
    }

    #[test]
    fn applied_sets_pop_newest_of_source() {
        let mut record = AppliedSets::<u32>::default();
        record.push(1, vec![10.0]);
        record.push(2, vec![20.0]);
        record.push(1, vec![30.0]);
        assert_eq!(record.pop(&1), Some(vec![30.0]));
        assert_eq!(record.pop(&1), Some(vec![10.0]));
        assert_eq!(record.pop(&1), None);
        assert_eq!(record.entries().len(), 1);
    }

    /// Effect acting on two fields of one component.
    #[derive(Component, Reflect, Default)]
    struct TestPair {
        first: f32,
        second: f32,
    }

    #[derive(Event, Reflect, Clone, Copy)]
    struct TestPairEffect {
        first: ValueModifier,
        second: ValueModifier,
    }

    impl StatusEffectApplicator<TestPair> for TestPairEffect {
        fn modifier(&self) -> ValueModifier {
            self.first
        }

        fn apply(&self, component: &mut TestPair, power: f32) {
            component.first = self.first.apply_scaled(component.first, power);
            component.second = self.second.apply_scaled(component.second, power);
        }

        fn map_modifiers(
            &self,
            component: &TestPair,
            mut f: impl FnMut(ValueModifier, f32) -> ValueModifier,
        ) -> Self {
            Self {
                first: f(self.first, component.first),
                second: f(self.second, component.second),
            }
        }
    }

    fn sourced_app(power: StatusEffectApplication<TestSpeed>) -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(StatusEffectPlugin::<TestSpeed, TestSpeedEffect>::new(power));
        app.add_plugins(SourcedStatusEffectPlugin::<TestSpeed, TestSpeedEffect, u32>::default());
        app.add_plugins(SourcedStatusEffectPlugin::<TestPair, TestPairEffect, u32>::default());
        app
    }

    fn apply_sourced(app: &mut App, entity: Entity, effect: TestSpeedEffect, source: u32) {
        app.world_mut().trigger(ApplySourcedStatusEffect {
            effect,
            entity,
            source,
        });
        app.world_mut().flush();
    }

    fn remove_sourced(
        app: &mut App,
        entity: Entity,
        effect: TestSpeedEffect,
        source: u32,
        unset: Unset,
    ) {
        app.world_mut().trigger(RemoveSourcedStatusEffect {
            effect,
            entity,
            source,
            unset,
        });
        app.world_mut().flush();
    }

    fn speed(app: &App, entity: Entity) -> f32 {
        app.world().get::<TestSpeed>(entity).unwrap().value
    }

    #[test]
    fn sourced_set_reverts_and_keeps_changes_made_in_between() {
        let mut app = sourced_app(StatusEffectApplication::linear());
        let entity = app.world_mut().spawn(TestSpeed::new(10.0)).id();
        let set = TestSpeedEffect(ValueModifier::Set(4.0));

        apply_sourced(&mut app, entity, set, 7);
        assert_eq!(speed(&app, entity), 4.0);

        app.world_mut().trigger(ApplyStatusEffect {
            effect: TestSpeedEffect(ValueModifier::Val(3.0)),
            entity,
        });
        remove_sourced(&mut app, entity, set, 7, Unset::Revert);

        assert_eq!(speed(&app, entity), 13.0);
        let record = app.world().get::<AppliedSets<u32>>(entity).unwrap();
        assert!(record.is_empty());
    }

    #[test]
    fn sourced_set_drop_keeps_value_and_forgets_record() {
        let mut app = sourced_app(StatusEffectApplication::linear());
        let entity = app.world_mut().spawn(TestSpeed::new(10.0)).id();
        let set = TestSpeedEffect(ValueModifier::Set(4.0));

        apply_sourced(&mut app, entity, set, 7);
        remove_sourced(&mut app, entity, set, 7, Unset::Drop);

        assert_eq!(speed(&app, entity), 4.0);
        let record = app.world().get::<AppliedSets<u32>>(entity).unwrap();
        assert!(record.is_empty());
    }

    #[test]
    fn sourced_repeated_set_unwinds_last_in_first_out() {
        let mut app = sourced_app(StatusEffectApplication::linear());
        let entity = app.world_mut().spawn(TestSpeed::new(10.0)).id();
        let set = TestSpeedEffect(ValueModifier::Set(4.0));

        apply_sourced(&mut app, entity, set, 7);
        apply_sourced(&mut app, entity, set, 7);
        remove_sourced(&mut app, entity, set, 7, Unset::Revert);
        assert_eq!(speed(&app, entity), 4.0);
        remove_sourced(&mut app, entity, set, 7, Unset::Revert);
        assert_eq!(speed(&app, entity), 10.0);
    }

    #[test]
    fn sourced_set_reverts_linearly_under_power_scaling() {
        let mut app = sourced_app(StatusEffectApplication::sqrt());
        let entity = app.world_mut().spawn(TestSpeed::new(10.0)).id();
        let set = TestSpeedEffect(ValueModifier::Set(4.0));

        apply_sourced(&mut app, entity, set, 7);
        assert_eq!(speed(&app, entity), 4.0);
        remove_sourced(&mut app, entity, set, 7, Unset::Revert);
        assert!((speed(&app, entity) - 10.0).abs() < 1e-4);
    }

    #[test]
    fn sourced_non_set_effect_is_negated_and_records_nothing() {
        let mut app = sourced_app(StatusEffectApplication::linear());
        let entity = app.world_mut().spawn(TestSpeed::new(10.0)).id();
        let add = TestSpeedEffect(ValueModifier::Val(5.0));

        apply_sourced(&mut app, entity, add, 7);
        assert_eq!(speed(&app, entity), 15.0);
        app.world_mut().flush();
        assert!(app.world().get::<AppliedSets<u32>>(entity).is_none());
        remove_sourced(&mut app, entity, add, 7, Unset::Drop);
        assert_eq!(speed(&app, entity), 10.0);
    }

    #[test]
    fn sourced_mixed_effect_reverts_only_its_set_slot() {
        let mut app = sourced_app(StatusEffectApplication::linear());
        let entity = app
            .world_mut()
            .spawn(TestPair {
                first: 10.0,
                second: 20.0,
            })
            .id();
        let effect = TestPairEffect {
            first: ValueModifier::Val(5.0),
            second: ValueModifier::Set(2.0),
        };
        let trigger_apply = ApplySourcedStatusEffect {
            effect,
            entity,
            source: 1u32,
        };
        app.world_mut().trigger(trigger_apply);
        app.world_mut().flush();
        let pair = app.world().get::<TestPair>(entity).unwrap();
        assert_eq!((pair.first, pair.second), (15.0, 2.0));

        app.world_mut().trigger(RemoveSourcedStatusEffect {
            effect,
            entity,
            source: 1u32,
            unset: Unset::Revert,
        });
        app.world_mut().flush();
        let pair = app.world().get::<TestPair>(entity).unwrap();
        assert_eq!((pair.first, pair.second), (10.0, 20.0));
    }

    #[test]
    fn sourced_set_auto_inserts_component_and_records() {
        let mut app = sourced_app(StatusEffectApplication::linear());
        let entity = app.world_mut().spawn_empty().id();
        let set = TestSpeedEffect(ValueModifier::Set(4.0));

        app.world_mut()
            .commands()
            .trigger(ApplySourcedStatusEffect {
                effect: set,
                entity,
                source: 7u32,
            });
        app.update();
        app.update();

        assert_eq!(speed(&app, entity), 4.0);
        remove_sourced(&mut app, entity, set, 7, Unset::Revert);
        assert_eq!(speed(&app, entity), 0.0);
    }

    #[test]
    fn sourced_applications_queued_together_all_record() {
        let mut app = sourced_app(StatusEffectApplication::linear());
        let entity = app.world_mut().spawn(TestSpeed::new(10.0)).id();
        let set = TestSpeedEffect(ValueModifier::Set(4.0));
        let add = TestSpeedEffect(ValueModifier::Val(1.0));

        {
            let mut commands = app.world_mut().commands();
            for effect in [set, add, set] {
                commands.trigger(ApplySourcedStatusEffect {
                    effect,
                    entity,
                    source: 7u32,
                });
            }
            commands.trigger(RemoveSourcedStatusEffect {
                effect: set,
                entity,
                source: 7u32,
                unset: Unset::Revert,
            });
        }
        app.world_mut().flush();

        // 10 -> 4 -> 5 -> 4, then the newest Set (from 5) is reverted
        assert_eq!(speed(&app, entity), 5.0);
        let record = app.world().get::<AppliedSets<u32>>(entity).unwrap();
        assert_eq!(record.entries().len(), 1);
    }
}
