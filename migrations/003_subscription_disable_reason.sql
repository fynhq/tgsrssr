-- 003_subscription_disable_reason.sql — record why a subscription was auto-disabled.
ALTER TABLE subscriptions ADD COLUMN disable_reason TEXT;
