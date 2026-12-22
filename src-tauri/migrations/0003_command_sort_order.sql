-- 0003_command_sort_order: 托盘命令显示顺序（主托盘命令列表 + 手动排序）
ALTER TABLE commands ADD COLUMN sort_order INTEGER NOT NULL DEFAULT 0;
