-- 音源实例的调度设置：role 为 NULL 时跟随插件清单角色；tier 越小越先请求，同层并列竞速。
ALTER TABLE source_instances ADD COLUMN role TEXT CHECK (role IN ('normal', 'fallback'));
ALTER TABLE source_instances ADD COLUMN tier INTEGER NOT NULL DEFAULT 1 CHECK (tier BETWEEN 1 AND 9);
