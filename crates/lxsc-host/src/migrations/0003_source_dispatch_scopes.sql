-- 将音源调度拆分为「其他平台（默认）」与「QQ 音乐（tx）」两份独立配置，并支持单边停用参与。
ALTER TABLE source_instances ADD COLUMN dispatch_enabled INTEGER NOT NULL DEFAULT 1 CHECK (dispatch_enabled IN (0, 1));
ALTER TABLE source_instances ADD COLUMN tx_enabled INTEGER NOT NULL DEFAULT 1 CHECK (tx_enabled IN (0, 1));
ALTER TABLE source_instances ADD COLUMN tx_role TEXT CHECK (tx_role IN ('normal', 'fallback'));
ALTER TABLE source_instances ADD COLUMN tx_tier INTEGER NOT NULL DEFAULT 1 CHECK (tx_tier BETWEEN 1 AND 9);
UPDATE source_instances SET tx_role = role, tx_tier = tier;
