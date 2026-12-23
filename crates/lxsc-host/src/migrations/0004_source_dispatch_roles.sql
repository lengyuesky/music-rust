-- 调度只分主力与兜底，兜底只由管理员指定：从未指定过角色的实例一律视为主力，不再跟随插件清单；层级取消。
UPDATE source_instances SET role = COALESCE(role, 'normal'), tx_role = COALESCE(tx_role, 'normal');
ALTER TABLE source_instances DROP COLUMN tier;
ALTER TABLE source_instances DROP COLUMN tx_tier;
