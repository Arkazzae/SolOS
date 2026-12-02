//! Motion. Everything that moves follows a critically damped spring: it
//! starts at once, settles without overshoot, and a new target mid-way
//! (a key held down, a quick second press) keeps its velocity, so motion
//! never jerks. Springs advance by the time between the frames actually
//! shown, solved exactly, so a missed frame does not slow them down.

#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub value: f32,
    pub target: f32,
    velocity: f32,
    /// Stiffness: about 6.6 / omega seconds to settle within 1%.
    omega: f32,
    /// Closer than this, and slower than ten of it a second, it snaps.
    epsilon: f32,
}

impl Spring {
    pub fn new(value: f32, omega: f32, epsilon: f32) -> Spring {
        Spring { value, target: value, velocity: 0.0, omega, epsilon }
    }

    pub fn to(&mut self, target: f32) {
        self.target = target;
    }

    /// Jumps to the target, at rest.
    pub fn settle(&mut self) {
        self.value = self.target;
        self.velocity = 0.0;
    }

    pub fn moving(&self) -> bool {
        self.value != self.target || self.velocity != 0.0
    }

    /// Advances by dt seconds.
    pub fn step(&mut self, dt: f32) {
        if !self.moving() {
            return;
        }
        // x(t) = (x0 + (v0 + omega x0) t) e^(-omega t), x the offset from the target.
        let x0 = self.value - self.target;
        let b = self.velocity + self.omega * x0;
        let e = (-self.omega * dt).exp();
        let x = (x0 + b * dt) * e;
        self.velocity = (b - self.omega * (x0 + b * dt)) * e;
        self.value = self.target + x;
        if x.abs() < self.epsilon && self.velocity.abs() < self.epsilon * 10.0 {
            self.value = self.target;
            self.velocity = 0.0;
        }
    }
}
